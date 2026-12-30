//! Codex custom-model catalog generation for codex's `model_catalog_json`.
//!
//! Codex only lists a model in its picker when the model is a first-class
//! catalog entry with `visibility: "list"` (and `supported_in_api: true`, or a
//! ChatGPT login). A model set only via the root `model` key is visible *only*
//! while it is the current value — which is why a stale preference replay makes
//! a custom model vanish, and why it cannot be re-selected once dropped.
//!
//! To make custom models first-class we generate a `model_catalog_json` file
//! and point `~/.codex/config.toml` at it. Because that key is a **whole-table
//! replace** (codex ignores its own catalog entirely once set), the generated
//! file must contain *every* model the user wants visible — so we auto-include
//! the current official catalog **verbatim** (minus any the user removed) and
//! append the user's custom entries.
//!
//! The official catalog is sourced at runtime from the codex codeg actually
//! launches (see [`crate::acp::codex_catalog_source`]); this module is the pure,
//! snapshot-in / catalog-out core. We store a **compact** intent
//! ([`CodexModelConfig`]: sparse `customs` + `excluded_officials`) so the set of
//! officials tracks whatever codex ships, and expand it against a provided
//! `snapshot` at write time.
//!
//! A single unknown enum value makes codex reject the *entire* catalog (every
//! model then vanishes), so custom overrides are **sanitized** here against the
//! authoritative enum sets before they can reach the file.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};


/// Official codex catalog snapshot compiled into the binary. Generated from the
/// `codex debug models --bundled` of the codex version codeg is tested with
/// (shape `{"models":[ ModelInfo, ... ]}`). This is only the **offline fallback**; the
/// live catalog is fetched at runtime by [`crate::acp::codex_catalog_source`].
const BUNDLED_SNAPSHOT: &str = include_str!("../../../../resources/codex/bundled-catalog.json");

/// File name (relative to `CODEX_HOME`) of the generated catalog codex reads.
pub const CATALOG_REL: &str = "codeg-model-catalog.json";
/// File name (relative to `CODEX_HOME`) of the compact source list we round-trip
/// back into the editor when no DB provider owns the list (api-key mode).
pub const SOURCE_REL: &str = "codeg-model-catalog.source.json";

/// Fields codeg owns/derives itself, so they are never captured as `overrides`
/// when importing a pre-existing catalog: `slug`/`display_name`/`context_window`
/// map to dedicated compact fields, and `visibility`/`supported_in_api`/
/// `priority`/`upgrade` are force-set by [`expand_to_catalog`].
const IMPORT_SKIP_KEYS: &[&str] = &[
    "slug",
    "display_name",
    "context_window",
    "visibility",
    "supported_in_api",
    "priority",
    "upgrade",
];

/// One strict-enum field: its allowed values and whether JSON `null` is also
/// accepted. Both halves are load-bearing — codex rejects the WHOLE catalog on
/// an unknown variant *and* on a `null` in a non-optional slot.
struct EnumSpec {
    allowed: &'static [&'static str],
    nullable: bool,
}

// Authoritative value sets + nullability, extracted from the codex binary itself
// by feeding it candidate catalogs and reading the full `unknown variant …,
// expected …` / `invalid type: null, expected …` errors (re-probed on 0.159.2
// and again on 0.170.0 and 0.171.0, unchanged since 0.147 bar
// `web_search_provider` —
// treat these as version-specific and re-probe when codex moves).
fn enum_spec_for(key: &str) -> Option<EnumSpec> {
    let spec = |allowed, nullable| Some(EnumSpec { allowed, nullable });
    match key {
        "default_reasoning_summary" => spec(&["auto", "concise", "detailed", "none"], false),
        "default_verbosity" => spec(&["low", "medium", "high"], true),
        "shell_type" => spec(
            &["default", "local", "unified_exec", "disabled", "shell_command"],
            false,
        ),
        // Only `freeform` is a variant; `function` would reject the whole catalog.
        "apply_patch_tool_type" => spec(&["freeform"], true),
        "web_search_tool_type" => spec(&["text", "text_and_image"], false),
        // `tool_mode` / `multi_agent_version` parse leniently (codex silently
        // downgrades an unknown value to `None`), but pinning them keeps the
        // written catalog honest about what the user actually selected.
        "tool_mode" => spec(&["direct", "code_mode", "code_mode_only"], true),
        "multi_agent_version" => spec(&["v1", "v2"], true),
        // New in 0.170.0 (`Option<WebSearchProvider>`), and strict: `"bogus"`
        // earns `unknown variant `bogus`, expected `standalone` or
        // `search_mcp`` and rejects the whole catalog, while `null` loads.
        // 0.166.0 ignores the key. No bundled model sets it yet.
        "web_search_provider" => spec(&["standalone", "search_mcp"], true),
        _ => None,
    }
}

/// `ModelInfo` fields codex parses as a plain `bool`. A string here ("true",
/// "yes", …) rejects the whole catalog, so the type is checked, not assumed.
///
/// `supports_parallel_tool_calls` is kept although 0.153.4 dropped the field
/// (it now parses as an ignored unknown key): guarding it still costs nothing
/// and keeps a stored override honest for anyone pinned to an older codex.
///
/// `supports_experimental_context` is the only `ModelInfo` field 0.154.0 added
/// (codex-acp 1.12.0 moves `@openai/codex` ^0.153.4 → ^0.154.0). It is strict:
/// `supports_experimental_context = "yes"` earns `invalid type: string "yes",
/// expected a boolean` and takes the WHOLE catalog down with it — probed
/// against the 0.154.0 binary, same as the rest of this list.
///
/// `node_repl_auto_review_required` / `node_repl_disabled` ship as booleans on
/// every entry and are just as strict: a string earns the same `expected a
/// boolean` rejection, and so does a `null` — probed against the 0.155.1
/// binary, which also re-confirmed every other entry here. The editor offers
/// no control for either, so only an imported or hand-edited override can
/// carry one, which is exactly the input this list exists to catch.
///
/// `supports_reasoning_effort_updates` is the only boolean 0.156.1 added
/// (codex-acp 1.13.1 moves `@openai/codex` ^0.155.1 → ^0.156.1). It ships on
/// every entry and is as strict as the rest: `"yes"` earns `expected a
/// boolean`, and so does `null` — probed against the 0.156.1 binary, which
/// also re-confirmed every other entry here and every enum set above. The one
/// other key the 0.156.1 snapshot newly carries, `default_service_tier`
/// (`"priority"` on GPT-6 Sol and Luna), is an optional string rather than an
/// enum — an unknown tier name parses and only a non-string is refused — so
/// it needs no entry in either list.
///
/// 0.158.0 (codex-acp 2.0.0 moves `@openai/codex` ^0.156.1 → ^0.158.0) adds no
/// `ModelInfo` field at all; it deletes the hidden `gpt-5.4` stub outright
/// (10 slugs). Re-probed against the 0.158.0 binary: `"yes"` and `null` in a
/// boolean still take the catalog down, and so does an unknown `shell_type`.
///
/// 0.159.x (codex-acp 2.0.1 moves `@openai/codex` ^0.158.0 → ^0.159.1) adds
/// GPT-6.1 Sol (11 slugs) and still no `ModelInfo` field: no key is new to the
/// catalog, and every existing entry keeps its previous key set (GPT-6.1 Sol
/// sets the optional `multi_agent_reasoning_effort` and omits
/// `default_service_tier`, which GPT-6 Sol does the other way round). Re-probed
/// against the 0.159.2 binary: each field below rejects both `"yes"` and `null`
/// (bar the ignored `supports_parallel_tool_calls`), no boolean-typed key sits
/// outside this list, and every enum set above is unchanged.
///
/// 0.160.1 (codex-acp 2.2.1 moves `@openai/codex` ^0.159.1 → ^0.160.1) ships
/// the bundled catalog byte for byte as 0.159.3 did and adds no `ModelInfo`
/// field. Re-probed against the 0.160.1 binary: every field here and every
/// enum set above behaves as on 0.159.3. Its one new key is nested — see
/// [`model_messages_override_is_safe`].
///
/// 0.164.0 (codex-acp 2.3.0 moves `@openai/codex` ^0.160.1 → ^0.164.0) ships
/// the same eleven models in the same order and priorities. Its bundled
/// catalog is 0.160.1's with the eleven `"instructions_variables": null`
/// members of `model_messages` gone: 0.164 no longer reads that member at
/// all, so a value of any type there now loads. No `ModelInfo` field was
/// added. Re-probed against the 0.164.0 binary: every field here and every
/// enum set above behaves as on 0.160.1.
///
/// 0.165.0 (codex-acp 2.4.0 moves `@openai/codex` ^0.164.0 → ^0.165.0) adds
/// GPT-6.1 Terra (12 slugs; file position three, priority 7) with the same
/// key set as every other entry, and changes no other model. No `ModelInfo`
/// field was added. Re-probed against the 0.165.0 binary: every field here
/// and every enum set above behaves as on 0.164.0, and both the 0.164.0 and
/// the 0.165.0 snapshot load whole. Its new keys are nested — see
/// [`model_messages_override_is_safe`].
///
/// 0.166.0 (codex-acp 2.6.0 moves `@openai/codex` ^0.165.0 → ^0.166.0) ships
/// a bundled catalog byte for byte 0.165.0's, so the snapshot is unchanged.
///
/// 0.170.0 (codex-acp 2.8.0 moves `@openai/codex` ^0.166.0 → ^0.170.0) adds
/// GPT-6.2 Sol (the new default, priority 1, a 500K window) and GPT-6.2 Astra
/// (priority 2, 272K), taking the catalog to 14 slugs; it raises GPT-6.1 Sol's
/// window from 272K to 500K and renumbers the rest. Its one new `ModelInfo`
/// field is the enum `web_search_provider` (see [`enum_spec_for`]); it drops
/// the never-serialized `used_fallback_model_metadata`, and adds no boolean.
/// Re-probed against the 0.170.0 binary: every field here rejects `"yes"` and
/// `null` (bar the ignored `supports_parallel_tool_calls`), every enum set
/// above behaves as on 0.166.0, and the snapshot loads whole. Its new nested
/// keys are in [`model_messages_override_is_safe`].
///
/// 0.171.0 (codex-acp 2.9.0 moves `@openai/codex` ^0.170.0 → ^0.171.0) ships
/// the bundled catalog byte for byte as 0.170.0 did, so the snapshot is
/// unchanged. Its one new `ModelInfo` field is the optional boolean in
/// [`NULLABLE_BOOL_FIELDS`]. Re-probed against the 0.171.0 binary: every field
/// here and every enum set above behaves as on 0.170.0, and so do the nested
/// `model_messages` texts.
///
/// 0.172.0 (codex-acp 2.12.1 moves `@openai/codex` ^0.171.0 → ^0.172.0) ships
/// the bundled catalog as 0.171.0 did and adds no top-level `ModelInfo` field;
/// `available_access_programs` gains the optional `daybreak_availability`,
/// which no bundled model sets and the editor does not offer. Re-probed
/// against the 0.172.0 binary: the snapshot loads whole, and `"yes"` in a
/// boolean or an optional boolean still takes the catalog down.
///
/// 0.177 (codex-acp 2.14.0 moves `@openai/codex` ^0.172.0 → ^0.176.0, 2.14.1
/// to ^0.177.3) adds GPT-6.3 Astra as the new default (priority 1, 272K, the
/// rest renumbered one down; 15 slugs). It is the first model with the
/// `persistent` reasoning effort and `audio` input, both of which 0.172.0
/// already loads, and adds no top-level `ModelInfo` field. Re-probed against
/// the 0.177.4 binary: every field here and every enum set above behaves as
/// on 0.172.0, bar `web_search_provider`, which now loads an unknown value
/// (kept in [`enum_spec_for`]: 0.170 to 0.176 still refuse one). Its new
/// nested keys are in [`model_messages_override_is_safe`].
///
/// 0.178.0 (codex-acp 2.16.1), 0.179.0 (codex-acp 2.17.0) and 0.180.0
/// (codex-acp 2.18.0) ship the same bundled catalog, so the snapshot is
/// unchanged. Not re-probed: 0.180.0 adds no top-level `ModelInfo` field, only
/// nested ones no bundled model sets (`model_messages.persistent_cost_budget`,
/// two in `ModelTokenBudgetConfig`), which pass through.
const BOOL_FIELDS: &[&str] = &[
    "use_responses_lite",
    "supported_in_api",
    "support_verbosity",
    "supports_parallel_tool_calls",
    "supports_search_tool",
    "supports_image_detail_original",
    "supports_reasoning_summary_parameter",
    "supports_experimental_context",
    "include_apps_usage_instructions",
    "include_plugin_usage_instructions",
    "include_skills_usage_instructions",
    "node_repl_auto_review_required",
    "node_repl_disabled",
    "supports_reasoning_effort_updates",
];

/// `ModelInfo` fields codex parses as an optional `bool`: a boolean or `null`
/// loads, anything else rejects the whole catalog.
///
/// `multi_agent_tools_in_code_mode` is new in 0.171.0. `"yes"` earns `invalid
/// type: string "yes", expected a boolean` there and `1` the same for an
/// integer, each taking every model down with it, while `null`, `true` and
/// `false` load — probed with a temporary `model_catalog_json`. 0.170.0
/// ignores the key whatever it holds, so an override saved under 0.170 would
/// fail the rebuild for 0.171 unchecked. No bundled model sets it yet, and the
/// editor offers no control for it.
const NULLABLE_BOOL_FIELDS: &[&str] = &["multi_agent_tools_in_code_mode"];

/// Whether a custom `overrides` entry is safe to write. A single value codex
/// can't parse rejects the entire catalog, so:
/// - strict enum fields must carry a string in their allowed set, or `null`
///   only where that enum is genuinely optional;
/// - boolean fields must carry an actual boolean (or `null`, for the optional
///   ones in [`NULLABLE_BOOL_FIELDS`]);
/// - `default_reasoning_level` must name one of the clone base's supported
///   efforts (codex 0.147 accepts it leniently, but older codex is strict and
///   the meaningful values are per-model anyway);
/// - `model_messages` must be an object (or `null`) whose plain-text members
///   are strings (see [`model_messages_override_is_safe`]);
/// - every other field passes through (unknown keys are ignored by codex).
fn sanitized_override(key: &str, value: &Value, base: Option<&Map<String, Value>>) -> bool {
    if key == "model_messages" {
        return model_messages_override_is_safe(value);
    }
    if let Some(spec) = enum_spec_for(key) {
        if value.is_null() {
            return spec.nullable;
        }
        return value
            .as_str()
            .map(|s| spec.allowed.contains(&s))
            .unwrap_or(false);
    }
    if BOOL_FIELDS.contains(&key) {
        return value.is_boolean();
    }
    if NULLABLE_BOOL_FIELDS.contains(&key) {
        return value.is_null() || value.is_boolean();
    }
    if value.is_null() {
        return true;
    }
    if key == "default_reasoning_level" {
        let Some(s) = value.as_str() else {
            return false;
        };
        return base
            .and_then(|b| b.get("supported_reasoning_levels"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|e| e.get("effort").and_then(Value::as_str))
                    .any(|e| e == s)
            })
            .unwrap_or(false);
    }
    true
}

/// The `ModelMessages` members that hold plain text. codex parses each as an
/// optional string, so `null` is fine and anything else is not.
const MODEL_MESSAGES_TEXT_FIELDS: &[&str] = &[
    "content_filter_guidance",
    "persistent_instructions",
    "instructions_template",
];

/// Whether a `model_messages` override is safe to write: `null`, or an object
/// whose plain-text members are strings.
///
/// codex parses the whole `model_messages` object strictly, and 0.160 added a
/// member to it: `content_filter_guidance`, the developer note it sends after
/// a content filter blocks a response. 0.159.3 ignored the key; 0.160.1 takes
/// a number there for `invalid type: integer 42, expected a string` and
/// rejects the WHOLE catalog, every model with it (probed with a temporary
/// `model_catalog_json`; a string and `null` both load). The other two
/// members, and the object itself, were already that strict: a number in
/// `persistent_instructions` or `instructions_template`, or a string for
/// `model_messages`, rejects the catalog on 0.159.3 as on 0.160.1. The editor
/// offers no control for any of this, so only an imported or hand-edited
/// override can carry one, which is the input these checks exist for. The
/// nested message tables beyond those members pass through as before.
///
/// 0.164 adds more strict members, all inside those nested tables
/// (`tools.incremental_tools`,
/// `tools.functions_namespace_functions_description_prefixes`,
/// `permissions.approved_prefixes`, two under `guardian_v2`); a mistyped one
/// rejects the whole catalog there, and 0.160.1 ignores them. They pass
/// through as well: none is in the bundled catalog or the editor, and the
/// codex that will load a catalog judges it before codeg publishes it
/// ([`crate::acp::codex_runtime`]).
///
/// 0.165 adds five more of the same kind, each of which 0.164.0 ignores and
/// 0.165.0 refuses when mistyped: `permissions.writable_root` and
/// `permissions.writable_roots` (strings), and `tools.history`,
/// `tools.notes` and `tools.context_management` (objects). They pass through
/// for the same reasons.
///
/// 0.170 adds more of them, every leaf a string that 0.166.0 ignores and
/// 0.170.0 refuses as a number (probed): `apps.usage_instructions`, the
/// `plugins.generic` / `plugins.selected` / `plugins.recommendations` texts,
/// and `tools.incremental_tools.exec_tools_update_hint` /
/// `exec_tools_removed_definitions_header`. Unlike the 0.164/0.165 members,
/// these ARE checked ([`MODEL_MESSAGES_NESTED_TEXT_FIELDS`]): a catalog saved
/// under 0.166, which loaded it whatever they held, is rebuilt for 0.170 from
/// the same overrides, and a mistyped one would fail that rebuild and leave
/// codex 0.170 pointed at a catalog it rejects.
///
/// 0.177 adds `persistent_turn_budget`, the instructions of the `persistent`
/// effort, checked for the same reason: 0.172.0 loads any value there, and
/// 0.177.4 refuses a table that is not one and a number in its `instructions`
/// or `deadline_template` (probed). Its `budget_seconds` /
/// `refresh_interval_seconds` are numbers, which pass through like the other
/// nested non-text members.
fn model_messages_override_is_safe(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Object(members) => {
            MODEL_MESSAGES_TEXT_FIELDS.iter().all(|field| {
                members
                    .get(*field)
                    .is_none_or(|text| text.is_null() || text.is_string())
            }) && MODEL_MESSAGES_NESTED_TEXT_FIELDS
                .iter()
                .all(|(path, leaves)| nested_text_is_safe(value, path, leaves))
        }
        _ => false,
    }
}

/// The `model_messages` tables codex 0.170 and 0.177 added (or added text to),
/// each with its plain-text members. Every table on the path is an optional
/// struct (`null` or an object) and every member an optional string; a value
/// of another type rejects the whole catalog on 0.170.0 / 0.177.4 (probed).
const MODEL_MESSAGES_NESTED_TEXT_FIELDS: &[(&[&str], &[&str])] = &[
    (&["apps"], &["usage_instructions"]),
    (&["plugins", "generic"], &["intro", "usage_instructions"]),
    (
        &["plugins", "selected"],
        &[
            "intro",
            "search_tools",
            "skill_namespace",
            "apps",
            "mcp_servers",
            "closing",
            "omitted",
        ],
    ),
    (&["plugins", "recommendations"], &["intro"]),
    (
        &["tools", "incremental_tools"],
        &[
            "exec_tools_update_hint",
            "exec_tools_removed_definitions_header",
        ],
    ),
    (
        &["persistent_turn_budget"],
        &["instructions", "deadline_template"],
    ),
];

/// Whether the table at `path` under `messages` is absent, `null`, or an
/// object whose `leaves` are absent, `null` or strings — and every table on
/// the way there is absent, `null` or an object.
fn nested_text_is_safe(messages: &Value, path: &[&str], leaves: &[&str]) -> bool {
    let mut table = messages;
    for key in path {
        match table.get(*key) {
            None | Some(Value::Null) => return true,
            Some(next @ Value::Object(_)) => table = next,
            Some(_) => return false,
        }
    }
    leaves.iter().all(|leaf| {
        table
            .get(*leaf)
            .is_none_or(|text| text.is_null() || text.is_string())
    })
}

/// One user-configured **custom** codex model, stored compactly. Heavy
/// `ModelInfo` fields are cloned from `base` at expansion time; `overrides`
/// holds only the fields the user actually changed. Field names mirror the TS
/// `CodexCustomEntry`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexCustomEntry {
    pub slug: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Snapshot slug whose full `ModelInfo` is the clone template.
    pub base: String,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub overrides: Map<String, Value>,
}

/// The shape a provider's model list came back in (see
/// [`crate::acp::codex_endpoint_catalog`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogFormat {
    /// A Codex-native catalog, `{"models":[ModelInfo…]}`.
    Native,
    /// An OpenAI list, `{"data":[{"id"…}]}`.
    OpenaiList,
}

impl CatalogFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            CatalogFormat::Native => "native",
            CatalogFormat::OpenaiList => "openai_list",
        }
    }
}

/// "Take the model list from the provider": present means the officials
/// come from the provider's own `/models` instead of codex's bundled catalog.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexCatalogIntent {
    /// The list URL when the user set one; absent means `base_url + /models`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The shape the list had when the user applied it. A refresh that comes
    /// back in the other shape is not published (the delete semantics of the
    /// two differ) until the user re-picks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<CatalogFormat>,
    /// OpenAI list only: the ids the user picked (an allowlist). A native
    /// catalog uses `excludedOfficials` as its blocklist instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<String>,
}

/// The compact intent stored in `provider.model` / the source sidecar. The set
/// of official models is **not** stored — it is auto-included from the runtime
/// snapshot at expand time, so it tracks whatever codex ships; only the user's
/// deviations (custom additions + removed officials) are persisted.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexModelConfig {
    #[serde(default)]
    pub customs: Vec<CodexCustomEntry>,
    /// Official slugs the user removed from the picker.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_officials: Vec<String>,
    /// Slug that becomes codex's root `model` + `OPENAI_MODEL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// Present ⇒ the officials come from the provider (see
    /// [`CodexCatalogIntent`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<CodexCatalogIntent>,
}

/// Parse the compiled-in offline snapshot into its `models` array (opaque
/// `Value`s), in codex's picker order (see [`sort_by_priority`]). Only used as
/// a fallback when the runtime catalog is unavailable.
pub fn bundled_snapshot_models() -> Vec<Value> {
    let mut models = serde_json::from_str::<Value>(BUNDLED_SNAPSHOT)
        .ok()
        .as_ref()
        .and_then(|v| v.get("models"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    sort_by_priority(&mut models);
    models
}

/// A catalog entry's `priority`: codex's picker position, ascending. An entry
/// without one sorts last.
fn priority_of(model: &Value) -> i64 {
    model
        .get("priority")
        .and_then(Value::as_i64)
        .unwrap_or(i64::MAX)
}

/// Put a catalog in the order codex itself presents it: ascending `priority`,
/// ties kept in catalog order (codex's `build_available_models` does a stable
/// `sort_by_key` on the same field, then marks the first visible entry the
/// default).
///
/// `codex debug models --bundled` prints entries in FILE order, and since
/// codex 0.159.1 that is no longer priority order: GPT-6.1 Sol was inserted
/// second, at priority 1, behind GPT-6 Astra's 2. Anything that reads "the
/// first entry" as "codex's first choice" has to sort first.
pub fn sort_by_priority(models: &mut [Value]) {
    models.sort_by_key(priority_of);
}

/// The safest default clone base: the highest-priority (lowest `priority`)
/// snapshot entry, so a stored `base` that codex later renames still expands to
/// a valid entry rather than one missing required fields.
pub fn fallback_base_slug(snapshot: &[Value]) -> Option<String> {
    snapshot
        .iter()
        .min_by_key(|m| priority_of(m))
        .and_then(|m| m.get("slug").and_then(Value::as_str))
        .map(str::to_owned)
}

fn slug_of(model: &Value) -> Option<&str> {
    model.get("slug").and_then(Value::as_str)
}

fn is_listable(model: &Value) -> bool {
    model.get("visibility").and_then(Value::as_str) == Some("list")
}

/// Expand a compact config into a full `{"models":[ ModelInfo, ... ]}` catalog.
///
/// Because `model_catalog_json` is a whole-table replace, the output contains
/// **all** official models (verbatim, so codex's hidden entries such as
/// `codex-auto-review` stay hidden) minus the ones the user removed, plus the
/// user's custom entries. Custom entries clone their `base` snapshot ModelInfo
/// (falling back to the highest-priority entry when `base` is unknown), apply
/// **sanitized** overrides, and are forced `visibility:"list"` +
/// `supported_in_api:true`. Priority is renumbered by final order — customs
/// first, then the officials in codex's own priority order, whatever order the
/// snapshot arrived in — so the picker ordering is deterministic without
/// colliding official priorities, and the officials keep the order (and the
/// default) codex would give them without the takeover.
pub fn expand_to_catalog(config: &CodexModelConfig, snapshot: &[Value]) -> Value {
    expand_catalog(config, snapshot, snapshot)
}

/// [`expand_to_catalog`] with the two roles of the snapshot split apart:
/// `listed` is what the picker shows besides the customs (codex's officials,
/// or the provider's own entries), `templates` is what a custom's `base` may
/// name — looked up in `listed` first, then here, falling back to the
/// highest-priority entry of `listed` (or of `templates` when `listed` is
/// empty). A custom whose slug a listed entry also has replaces that entry,
/// so the picker never shows the same model twice.
pub fn expand_catalog(config: &CodexModelConfig, listed: &[Value], templates: &[Value]) -> Value {
    let excluded: HashSet<&str> = config
        .excluded_officials
        .iter()
        .map(String::as_str)
        .collect();
    let fallback = fallback_base_slug(listed).or_else(|| fallback_base_slug(templates));
    let mut out: Vec<Value> = Vec::with_capacity(config.customs.len() + listed.len());
    let find_base = |slug: &str| {
        listed
            .iter()
            .find(|m| slug_of(m) == Some(slug))
            .or_else(|| templates.iter().find(|m| slug_of(m) == Some(slug)))
    };

    // Customs first — surface the user's own models at the top of the picker.
    for c in &config.customs {
        let base = find_base(c.base.as_str()).or_else(|| fallback.as_deref().and_then(find_base));
        let base_obj = base.and_then(Value::as_object);
        let mut obj = base_obj.cloned().unwrap_or_default();

        for (k, v) in &c.overrides {
            if sanitized_override(k, v, base_obj) {
                obj.insert(k.clone(), v.clone());
            }
        }

        obj.insert("slug".into(), Value::String(c.slug.clone()));
        obj.insert(
            "display_name".into(),
            Value::String(c.display_name.clone().unwrap_or_else(|| c.slug.clone())),
        );
        if let Some(cw) = c.context_window {
            obj.insert("context_window".into(), Value::from(cw));
            let max = obj
                .get("max_context_window")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .max(cw);
            obj.insert("max_context_window".into(), Value::from(max));
        }
        obj.insert("visibility".into(), Value::String("list".into()));
        obj.insert("supported_in_api".into(), Value::Bool(true));
        obj.insert("upgrade".into(), Value::Null);
        out.push(Value::Object(obj));
    }

    // Then every official verbatim, minus the ones the user removed. A removal
    // only applies to models codex actually *lists*: codex retires a model by
    // flipping it to `hide` while keeping it around as a migration stub (its
    // `upgrade` block) or for internal use (`codex-auto-review`), and dropping
    // those breaks codex rather than tidying the picker.
    //
    // Walked in priority order, not snapshot order: the renumbering below turns
    // position into priority, so a snapshot in file order (see
    // `sort_by_priority`) would otherwise hand GPT-6 Astra the slot — and the
    // default — codex gives GPT-6.1 Sol.
    let custom_slugs: HashSet<&str> = config.customs.iter().map(|c| c.slug.as_str()).collect();
    let mut officials: Vec<&Value> = listed.iter().collect();
    officials.sort_by_key(|m| priority_of(m));
    for m in officials {
        if let Some(slug) = slug_of(m) {
            if excluded.contains(slug) && is_listable(m) {
                continue;
            }
            if custom_slugs.contains(slug) {
                continue;
            }
            out.push(m.clone());
        }
    }

    // Renumber priority by final order so ordering is deterministic.
    for (i, entry) in out.iter_mut().enumerate() {
        if let Some(o) = entry.as_object_mut() {
            o.insert("priority".into(), Value::from(i as i64));
        }
    }

    Value::Object(Map::from_iter([("models".to_string(), Value::Array(out))]))
}

/// The default model slug written as codex's root `model`: the explicit
/// `default` when it names a listed model, else the first custom, else the
/// non-excluded listable official codex itself ranks first (lowest `priority`),
/// else `None`.
pub fn default_slug(config: &CodexModelConfig, snapshot: &[Value]) -> Option<String> {
    let excluded: HashSet<&str> = config
        .excluded_officials
        .iter()
        .map(String::as_str)
        .collect();
    let is_listed = |slug: &str| -> bool {
        config.customs.iter().any(|c| c.slug == slug)
            || snapshot
                .iter()
                .any(|m| slug_of(m) == Some(slug) && !excluded.contains(slug))
    };
    if let Some(d) = &config.default {
        if is_listed(d) {
            return Some(d.clone());
        }
    }
    if let Some(c) = config.customs.first() {
        return Some(c.slug.clone());
    }
    // `min_by_key` keeps the first of equal keys, matching codex's stable sort.
    snapshot
        .iter()
        .filter(|m| slug_of(m).map(|s| !excluded.contains(s)).unwrap_or(false) && is_listable(m))
        .min_by_key(|m| priority_of(m))
        .and_then(|m| slug_of(m).map(str::to_owned))
}

/// Whether the config still deviates from codex's own catalog **in a way that
/// applies** — i.e. "feature off", so codex should use its own catalog
/// untouched. Removals of models codex has since retired to `hide` are ghosts:
/// [`expand_to_catalog`] ignores them, so a config carrying only ghosts would
/// have codeg replace the whole model table (freezing the official list) for a
/// result identical to codex's own. Treating it as empty hands control back.
pub fn is_effectively_empty(config: &CodexModelConfig, snapshot: &[Value]) -> bool {
    // Taking the list from the provider is a deviation of its own, whatever
    // else is (or is not) set.
    if !config.customs.is_empty() || config.catalog.is_some() {
        return false;
    }
    let listable: HashSet<&str> = snapshot
        .iter()
        .filter(|m| is_listable(m))
        .filter_map(|m| slug_of(m))
        .collect();
    // An empty/unavailable snapshot can't prove a removal is stale — stay
    // conservative and keep whatever the user configured.
    if listable.is_empty() {
        return config.excluded_officials.is_empty();
    }
    !config
        .excluded_officials
        .iter()
        .any(|s| listable.contains(s.as_str()))
}

/// The default slug for `OPENAI_MODEL` / root `model` **without** a snapshot:
/// the explicit `default`, else the first custom. Officials are omitted (they
/// need the snapshot to enumerate); when neither is set the caller leaves the
/// key unset so codex picks its own default from its catalog. Used on the env /
/// provider paths that don't (and shouldn't) spawn codex.
pub fn default_slug_for_env(config: &CodexModelConfig) -> Option<String> {
    config
        .default
        .clone()
        .or_else(|| config.customs.first().map(|c| c.slug.clone()))
}

/// Map one legacy `{slug,base,…}` entry (or the old `CodexModelEntry` shape)
/// into a custom entry.
fn legacy_value_to_custom(m: &Value) -> Option<CodexCustomEntry> {
    let obj = m.as_object()?;
    let slug = obj
        .get("slug")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let base = obj
        .get("base")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(slug)
        .to_string();
    let overrides = obj
        .get("overrides")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    Some(CodexCustomEntry {
        slug: slug.to_string(),
        display_name: obj
            .get("displayName")
            .or_else(|| obj.get("display_name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        context_window: obj
            .get("contextWindow")
            .or_else(|| obj.get("context_window"))
            .and_then(Value::as_u64),
        base,
        overrides,
    })
}

fn single_custom_config(slug: &str) -> CodexModelConfig {
    let slug = slug.trim().to_string();
    if slug.is_empty() {
        return CodexModelConfig::default();
    }
    CodexModelConfig {
        customs: vec![CodexCustomEntry {
            slug: slug.clone(),
            display_name: None,
            context_window: None,
            base: slug.clone(),
            overrides: Map::new(),
        }],
        excluded_officials: Vec::new(),
        default: Some(slug),
        catalog: None,
    }
}

/// Read a stored `catalog` leniently: a value this build cannot read (an
/// unknown `format` a newer codeg wrote, say) keeps what it can rather than
/// dropping the provider source — or, worse, the whole config with it.
fn parse_catalog_intent(value: &Value) -> Option<CodexCatalogIntent> {
    let obj = value.as_object()?;
    let url = obj
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let format = obj
        .get("format")
        .and_then(|f| serde_json::from_value::<CatalogFormat>(f.clone()).ok());
    let mut selected: Vec<String> = obj
        .get("selected")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    selected.sort();
    selected.dedup();
    Some(CodexCatalogIntent {
        url,
        format,
        selected,
    })
}

/// Parse the compact config from a stored value, leniently and with migration.
///
/// - `None`/blank → empty config (feature off).
/// - New shape `{"customs":[…],"excludedOfficials":[…],"default":…,
///   "catalog":{…}}` → parsed; any one of the keys is enough.
/// - Legacy `{"models":[…],"default":…}` → each model migrated to a custom.
/// - Any other JSON object → empty config.
/// - A bare slug (JSON-quoted or not) → a single custom cloning that slug.
pub fn parse_model_config(raw: Option<&str>) -> CodexModelConfig {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return CodexModelConfig::default();
    };

    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(mut obj)) => {
            if obj.contains_key("customs")
                || obj.contains_key("excludedOfficials")
                || obj.contains_key("catalog")
            {
                let catalog = obj
                    .remove("catalog")
                    .as_ref()
                    .and_then(parse_catalog_intent);
                let mut config: CodexModelConfig =
                    serde_json::from_value(Value::Object(obj)).unwrap_or_default();
                config.catalog = catalog;
                return config;
            }
            if let Some(models) = obj.get("models").and_then(Value::as_array) {
                return CodexModelConfig {
                    customs: models.iter().filter_map(legacy_value_to_custom).collect(),
                    excluded_officials: Vec::new(),
                    default: obj
                        .get("default")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    catalog: None,
                };
            }
            CodexModelConfig::default()
        }
        Ok(Value::String(s)) => single_custom_config(&s),
        _ => single_custom_config(raw),
    }
}

/// Adopt a **pre-existing** `{"models":[ ModelInfo, ... ]}` catalog (one the user
/// configured by hand, or codeg's own catalog when its source sidecar is missing)
/// into the compact config, reconciled against the live official catalog:
/// non-official models become `customs`, listable officials **absent** from the
/// foreign catalog are recorded as `excluded_officials` (the user removed them),
/// and `root_model` seeds `default`. This makes the editor show the user's real
/// intent instead of appearing empty (and being clobbered on the next save).
pub fn import_catalog(
    catalog: &Value,
    root_model: Option<&str>,
    snapshot: &[Value],
) -> CodexModelConfig {
    let official_slugs: HashSet<&str> = snapshot.iter().filter_map(|m| slug_of(m)).collect();
    let fallback = fallback_base_slug(snapshot).unwrap_or_default();
    let foreign: Vec<&Map<String, Value>> = catalog
        .get("models")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_object).collect())
        .unwrap_or_default();
    let foreign_slugs: HashSet<&str> = foreign
        .iter()
        .filter_map(|o| o.get("slug").and_then(Value::as_str))
        .collect();

    let base_obj = snapshot
        .iter()
        .find(|b| slug_of(b) == Some(fallback.as_str()))
        .and_then(Value::as_object);

    let mut customs = Vec::new();
    for obj in &foreign {
        let Some(slug) = obj
            .get("slug")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        // An official the user kept needs no storage — it is auto-included.
        if official_slugs.contains(slug) {
            continue;
        }
        let mut overrides = Map::new();
        for (k, v) in *obj {
            if IMPORT_SKIP_KEYS.contains(&k.as_str()) {
                continue;
            }
            if base_obj.and_then(|b| b.get(k)) != Some(v) {
                overrides.insert(k.clone(), v.clone());
            }
        }
        customs.push(CodexCustomEntry {
            slug: slug.to_string(),
            display_name: obj
                .get("display_name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            context_window: obj.get("context_window").and_then(Value::as_u64),
            base: fallback.clone(),
            overrides,
        });
    }

    // Listable officials the foreign catalog dropped = deliberately removed.
    // Hidden officials are never inferred-excluded (the user likely never saw
    // them, and they may back codex internals).
    let excluded_officials: Vec<String> = snapshot
        .iter()
        .filter(|m| is_listable(m))
        .filter_map(|m| slug_of(m))
        .filter(|s| !foreign_slugs.contains(s))
        .map(str::to_owned)
        .collect();

    let default = root_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    CodexModelConfig {
        customs,
        excluded_officials,
        default,
        catalog: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap() -> Vec<Value> {
        bundled_snapshot_models()
    }

    fn find<'a>(cat: &'a Value, slug: &str) -> Option<&'a Value> {
        cat.get("models")?
            .as_array()?
            .iter()
            .find(|m| slug_of(m) == Some(slug))
    }

    fn slugs(cat: &Value) -> Vec<String> {
        cat.get("models")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|m| slug_of(m).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn bundled_snapshot_matches_launched_codex_shape() {
        let models = snap();
        assert_eq!(
            models.len(),
            15,
            "snapshot should carry the catalog codex 0.177 ships"
        );
        // 0.158.0 deleted gpt-5.4 outright (it had shipped hidden, as a
        // retirement stub) rather than hiding it any further.
        assert!(models.iter().all(|m| slug_of(m) != Some("gpt-5.4")));
        assert!(models.iter().any(|m| slug_of(m) == Some("gpt-6-astra")));
        // 0.156.1 adds GPT-6 Sol and Luna, 0.159.1 GPT-6.1 Sol, 0.165.0
        // GPT-6.1 Terra, 0.170.0 GPT-6.2 Sol and Astra, 0.177 GPT-6.3 Astra;
        // all listed.
        for added in [
            "gpt-6-sol",
            "gpt-6-luna",
            "gpt-6.1-sol",
            "gpt-6.1-terra",
            "gpt-6.2-sol",
            "gpt-6.2-astra",
            "gpt-6.3-astra",
        ] {
            let m = models
                .iter()
                .find(|m| slug_of(m) == Some(added))
                .unwrap_or_else(|| panic!("{added} missing — regenerate the snapshot"));
            assert!(is_listable(m), "{added} should be listed");
        }
        assert!(models.iter().any(|m| slug_of(m) == Some("gpt-5.6-sol")));
        assert!(models.iter().any(|m| slug_of(m) == Some("gpt-5.5")));
        // codex-auto-review ships hidden.
        let review = models
            .iter()
            .find(|m| slug_of(m) == Some("codex-auto-review"))
            .expect("present");
        assert_eq!(review.get("visibility").unwrap(), "hide");
        // Every codex required ModelInfo field present on entry 0.
        let required = [
            "slug",
            "display_name",
            "visibility",
            "supported_in_api",
            "priority",
            "supported_reasoning_levels",
            "support_verbosity",
            "shell_type",
            "web_search_tool_type",
            "experimental_supported_tools",
            "base_instructions",
            "truncation_policy",
        ];
        for f in required {
            assert!(models[0].get(f).is_some(), "missing required field {f}");
        }
        // Fields codex retired: 0.147 renamed `supports_reasoning_summaries` to
        // `supports_reasoning_summary_parameter` and 0.153 dropped
        // `supports_parallel_tool_calls`. Both are now unknown keys codex simply
        // ignores, and neither is serialized, so seeing one back means the
        // snapshot went stale rather than being regenerated.
        for gone in [
            "supports_reasoning_summaries",
            "supports_parallel_tool_calls",
        ] {
            assert!(
                models.iter().all(|m| m.get(gone).is_none()),
                "codex dropped {gone} — regenerate the snapshot"
            );
        }
        // 0.177 makes GPT-6.3 Astra codex's default (priority 1; GPT-6.2 Sol
        // had it from 0.170.0, GPT-6.1 Sol from 0.159.1), and the loader hands
        // the catalog out in that order.
        assert_eq!(
            fallback_base_slug(&models).as_deref(),
            Some("gpt-6.3-astra")
        );
        assert_eq!(slug_of(&models[0]), Some("gpt-6.3-astra"));
    }

    /// The snapshot file is `codex debug models --bundled` verbatim, so it is in
    /// FILE order, and 0.159.1 stopped keeping that in priority order. Anything
    /// that turns position into rank must see codex's order instead — or the
    /// generated catalog puts GPT-6 Astra where codex puts GPT-6.1 Sol (and,
    /// from 0.170.0, GPT-6.1 Sol where codex puts GPT-6.1 Terra).
    #[test]
    fn readers_rank_by_priority_not_snapshot_order() {
        let raw: Vec<Value> = serde_json::from_str::<Value>(BUNDLED_SNAPSHOT)
            .expect("snapshot parses")["models"]
            .as_array()
            .expect("models array")
            .clone();
        // The precondition this test exists for: in the 0.177 file GPT-6
        // Astra (priority 6) is listed ahead of GPT-6.1 Sol (5), and that ahead
        // of GPT-6.1 Terra (4).
        let at = |i: usize| (slug_of(&raw[i]), priority_of(&raw[i]));
        assert_eq!(at(3), (Some("gpt-6-astra"), 6));
        assert_eq!(at(4), (Some("gpt-6.1-sol"), 5));
        assert_eq!(at(5), (Some("gpt-6.1-terra"), 4));

        // The loader sorts.
        let loaded: Vec<i64> = snap().iter().map(priority_of).collect();
        assert!(loaded.windows(2).all(|w| w[0] <= w[1]), "{loaded:?}");

        // Handed the raw file order, expansion still lists the officials in
        // codex's order: 6.3 Astra, 6.2 Sol, 6.2 Astra, 6.1 Terra, 6.1 Sol,
        // 6 Astra, ….
        let removal = excluding(&["gpt-5.5"]);
        let cat = expand_to_catalog(&removal, &raw);
        let out = slugs(&cat);
        assert_eq!(
            out[..6],
            [
                "gpt-6.3-astra",
                "gpt-6.2-sol",
                "gpt-6.2-astra",
                "gpt-6.1-terra",
                "gpt-6.1-sol",
                "gpt-6-astra"
            ]
        );
        // …and renumbering keeps it that way, so codex marks 6.3 Astra default.
        let min = cat["models"]
            .as_array()
            .unwrap()
            .iter()
            .min_by_key(|m| priority_of(m))
            .unwrap();
        assert_eq!(slug_of(min), Some("gpt-6.3-astra"));
        // The root `model` codeg writes for that config agrees.
        assert_eq!(
            default_slug(&removal, &raw).as_deref(),
            Some("gpt-6.3-astra")
        );

        // A custom still leads, ahead of every official.
        let with_custom = CodexModelConfig {
            customs: vec![CodexCustomEntry {
                slug: "gw/x".into(),
                display_name: None,
                context_window: None,
                base: "gpt-5.6-sol".into(),
                overrides: Map::new(),
            }],
            ..Default::default()
        };
        let out = slugs(&expand_to_catalog(&with_custom, &raw));
        assert_eq!(out[..3], ["gw/x", "gpt-6.3-astra", "gpt-6.2-sol"]);
    }

    #[test]
    fn expand_auto_includes_officials_and_forces_only_customs() {
        let config = CodexModelConfig {
            customs: vec![CodexCustomEntry {
                slug: "gw/opus".into(),
                display_name: Some("Gateway Opus".into()),
                context_window: Some(123_456),
                base: "gpt-5.6-sol".into(),
                overrides: Map::new(),
            }],
            excluded_officials: Vec::new(),
            default: None,
            catalog: None,
        };
        let cat = expand_to_catalog(&config, &snap());
        // All 15 officials auto-included + 1 custom = 16.
        assert_eq!(slugs(&cat).len(), 16);
        // Custom is first (top of picker) and forced list + api.
        let c = find(&cat, "gw/opus").expect("custom present");
        assert_eq!(c.get("visibility").unwrap(), "list");
        assert_eq!(c.get("supported_in_api").unwrap(), &Value::Bool(true));
        assert_eq!(c.get("priority").unwrap().as_i64(), Some(0));
        assert!(c.get("base_instructions").and_then(Value::as_str).is_some());
        // codex 0.156.1 points gpt-5.6-sol at gpt-6-sol through an `upgrade`
        // block, which codex's TUI raises as a model-migration prompt. A custom
        // that clones it must not inherit a migration offer for a model it is
        // not, so the base's block is cleared — the official itself keeps it
        // verbatim.
        assert_eq!(c.get("upgrade"), Some(&Value::Null));
        let official = find(&cat, "gpt-5.6-sol").expect("official present");
        assert_eq!(
            official.pointer("/upgrade/model").and_then(Value::as_str),
            Some("gpt-6-sol")
        );
        // Official preserved VERBATIM — hidden stays hidden.
        let review = find(&cat, "codex-auto-review").expect("official present");
        assert_eq!(review.get("visibility").unwrap(), "hide");
    }

    fn excluding(slugs: &[&str]) -> CodexModelConfig {
        CodexModelConfig {
            customs: Vec::new(),
            excluded_officials: slugs.iter().map(|s| s.to_string()).collect(),
            default: None,
            catalog: None,
        }
    }

    #[test]
    fn expand_excludes_removed_officials_and_empty_is_off() {
        let config = excluding(&["gpt-5.5"]);
        let cat = expand_to_catalog(&config, &snap());
        let s = slugs(&cat);
        assert!(!s.iter().any(|x| x == "gpt-5.5"));
        assert!(s.iter().any(|x| x == "gpt-5.6-sol"));
        // Empty config = feature off.
        assert!(is_effectively_empty(&CodexModelConfig::default(), &snap()));
        assert!(!is_effectively_empty(&config, &snap()));
    }

    /// codex retires a model by flipping it to `hide` (keeping its `upgrade`
    /// migration stub), which turns an old removal into a ghost. Honouring the
    /// ghost would delete the stub from the table codex reads.
    #[test]
    fn expand_keeps_hidden_officials_even_when_excluded() {
        let s = snap();
        // The two daybreak builds ship hidden; codex-auto-review always is.
        for slug in [
            "gpt-daybreak-blue-latest",
            "gpt-daybreak-red-latest",
            "codex-auto-review",
        ] {
            let hidden = s
                .iter()
                .find(|m| slug_of(m) == Some(slug))
                .expect("in snapshot");
            assert_eq!(hidden.get("visibility").unwrap(), "hide", "{slug}");
        }
        let cat = expand_to_catalog(
            &excluding(&["gpt-daybreak-red-latest", "gpt-daybreak-blue-latest"]),
            &s,
        );
        let out = slugs(&cat);
        assert!(out.iter().any(|x| x == "gpt-daybreak-red-latest"));
        assert!(out.iter().any(|x| x == "gpt-daybreak-blue-latest"));
        assert_eq!(out.len(), s.len(), "nothing dropped");
    }

    #[test]
    fn effectively_empty_ignores_ghost_exclusions() {
        let s = snap();
        // Only stale removals of now-hidden officials → hand control back.
        assert!(is_effectively_empty(
            &excluding(&["gpt-5.4", "gpt-daybreak-blue-latest"]),
            &s
        ));
        // A removal that still applies keeps the takeover.
        assert!(!is_effectively_empty(&excluding(&["gpt-5.5"]), &s));
        // Mixed: the live one wins.
        assert!(!is_effectively_empty(&excluding(&["gpt-5.4", "gpt-5.5"]), &s));
        // codex 0.155.1 DELETED gpt-5.2 and gpt-5.4-mini outright rather than
        // hiding them, which is the other way a stored exclusion goes stale. A
        // slug that is not in the catalog at all cannot be listable either, so
        // it reads as a ghost by the same rule and control goes back to codex.
        assert!(is_effectively_empty(
            &excluding(&["gpt-5.2", "gpt-5.4-mini"]),
            &s
        ));
        // A custom always counts.
        let with_custom = CodexModelConfig {
            customs: vec![CodexCustomEntry {
                slug: "gw/x".into(),
                display_name: None,
                context_window: None,
                base: "gpt-5.6-sol".into(),
                overrides: Map::new(),
            }],
            ..Default::default()
        };
        assert!(!is_effectively_empty(&with_custom, &s));
        // No snapshot → can't prove staleness, so don't discard the intent.
        assert!(!is_effectively_empty(&excluding(&["gpt-5.4"]), &[]));
        assert!(is_effectively_empty(&CodexModelConfig::default(), &s));
    }

    #[test]
    fn expand_sanitizes_bad_enums_but_keeps_valid_ones() {
        let config = CodexModelConfig {
            customs: vec![CodexCustomEntry {
                slug: "gw/x".into(),
                display_name: None,
                context_window: None,
                base: "gpt-5.6-sol".into(),
                overrides: Map::from_iter([
                    // Invalid → must be dropped (would reject the whole catalog).
                    ("shell_type".into(), Value::String("bogus".into())),
                    ("default_verbosity".into(), Value::String("screaming".into())),
                    // `function` is NOT a valid apply_patch variant on codex 0.144.
                    ("apply_patch_tool_type".into(), Value::String("function".into())),
                    // Valid → must be kept.
                    ("supports_search_tool".into(), Value::Bool(true)),
                    ("default_reasoning_summary".into(), Value::String("concise".into())),
                ]),
            }],
            excluded_officials: Vec::new(),
            default: None,
            catalog: None,
        };
        let cat = expand_to_catalog(&config, &snap());
        let x = find(&cat, "gw/x").expect("present");
        // Bad enum values fell back to the base's (never the invalid string).
        assert_ne!(x.get("shell_type").unwrap(), "bogus");
        assert_ne!(x.get("default_verbosity").unwrap(), "screaming");
        assert_ne!(x.get("apply_patch_tool_type").unwrap(), "function");
        // Valid overrides preserved.
        assert_eq!(x.get("supports_search_tool").unwrap(), &Value::Bool(true));
        assert_eq!(x.get("default_reasoning_summary").unwrap(), "concise");
    }

    /// Nullability is per-key: codex answers `invalid type: null, expected
    /// string or map` for the non-optional enums and rejects the whole catalog,
    /// so a stray `null` (from a legacy override or an imported hand-written
    /// file) must be dropped rather than written.
    #[test]
    fn expand_rejects_null_in_non_nullable_enums_but_allows_optional_ones() {
        let config = CodexModelConfig {
            customs: vec![CodexCustomEntry {
                slug: "gw/n".into(),
                display_name: None,
                context_window: None,
                base: "gpt-5.6-sol".into(),
                overrides: Map::from_iter([
                    ("default_reasoning_summary".into(), Value::Null),
                    ("web_search_tool_type".into(), Value::Null),
                    ("shell_type".into(), Value::Null),
                    // These three ARE optional in codex.
                    ("apply_patch_tool_type".into(), Value::Null),
                    ("tool_mode".into(), Value::Null),
                    ("multi_agent_version".into(), Value::Null),
                ]),
            }],
            ..Default::default()
        };
        let cat = expand_to_catalog(&config, &snap());
        let x = find(&cat, "gw/n").expect("present");
        for key in ["default_reasoning_summary", "web_search_tool_type", "shell_type"] {
            assert!(!x.get(key).unwrap().is_null(), "{key} must keep the base value");
        }
        for key in ["apply_patch_tool_type", "tool_mode", "multi_agent_version"] {
            assert!(x.get(key).unwrap().is_null(), "{key} must accept null");
        }
    }

    /// codex 0.170.0's `web_search_provider` is a strict optional enum: an
    /// unknown value rejects the whole catalog (probed), `null` and the two
    /// variants load. The bundled models leave it unset, so a dropped value
    /// leaves the key out.
    #[test]
    fn expand_sanitizes_web_search_provider() {
        let entry = |slug: &str, value: Value| CodexCustomEntry {
            slug: slug.into(),
            display_name: None,
            context_window: None,
            base: "gpt-6.2-sol".into(),
            overrides: Map::from_iter([("web_search_provider".into(), value)]),
        };
        let config = CodexModelConfig {
            customs: vec![
                entry("gw/bogus", Value::String("bogus".into())),
                entry("gw/number", Value::from(1)),
                entry("gw/null", Value::Null),
                entry("gw/mcp", Value::String("search_mcp".into())),
                entry("gw/standalone", Value::String("standalone".into())),
            ],
            ..Default::default()
        };
        let cat = expand_to_catalog(&config, &snap());
        let provider = |slug: &str| find(&cat, slug).expect(slug).get("web_search_provider");
        assert_eq!(provider("gw/bogus"), None);
        assert_eq!(provider("gw/number"), None);
        assert_eq!(provider("gw/null"), Some(&Value::Null));
        assert_eq!(provider("gw/mcp").unwrap(), "search_mcp");
        assert_eq!(provider("gw/standalone").unwrap(), "standalone");
    }

    /// codex 0.171.0's `multi_agent_tools_in_code_mode` is an optional boolean:
    /// a string or a number in it rejects the whole catalog (probed), `null`
    /// and both booleans load. No bundled model sets it, so a dropped value
    /// leaves the key out.
    #[test]
    fn expand_sanitizes_multi_agent_tools_in_code_mode() {
        let entry = |slug: &str, value: Value| CodexCustomEntry {
            slug: slug.into(),
            display_name: None,
            context_window: None,
            base: "gpt-6.2-sol".into(),
            overrides: Map::from_iter([("multi_agent_tools_in_code_mode".into(), value)]),
        };
        let config = CodexModelConfig {
            customs: vec![
                entry("gw/string", Value::String("yes".into())),
                entry("gw/number", Value::from(1)),
                entry("gw/null", Value::Null),
                entry("gw/true", Value::Bool(true)),
                entry("gw/false", Value::Bool(false)),
            ],
            ..Default::default()
        };
        let cat = expand_to_catalog(&config, &snap());
        let field =
            |slug: &str| find(&cat, slug).expect(slug).get("multi_agent_tools_in_code_mode");
        assert_eq!(field("gw/string"), None);
        assert_eq!(field("gw/number"), None);
        assert_eq!(field("gw/null"), Some(&Value::Null));
        assert_eq!(field("gw/true"), Some(&Value::Bool(true)));
        assert_eq!(field("gw/false"), Some(&Value::Bool(false)));
    }

    /// The compatibility template the editor writes must survive sanitization
    /// intact — it is the whole point of the "third-party gateway" preset.
    #[test]
    fn expand_keeps_the_openai_compatible_override_bundle() {
        let config = CodexModelConfig {
            customs: vec![CodexCustomEntry {
                slug: "gw/compat".into(),
                display_name: None,
                context_window: None,
                base: "gpt-5.6-sol".into(),
                overrides: Map::from_iter([
                    ("tool_mode".into(), Value::Null),
                    ("multi_agent_version".into(), Value::Null),
                    ("use_responses_lite".into(), Value::Bool(false)),
                    ("apply_patch_tool_type".into(), Value::Null),
                    ("supports_image_detail_original".into(), Value::Bool(false)),
                ]),
            }],
            ..Default::default()
        };
        let x = expand_to_catalog(&config, &snap());
        let x = find(&x, "gw/compat").expect("present");
        assert!(x.get("tool_mode").unwrap().is_null());
        assert!(x.get("multi_agent_version").unwrap().is_null());
        assert!(x.get("apply_patch_tool_type").unwrap().is_null());
        assert_eq!(x.get("use_responses_lite").unwrap(), &Value::Bool(false));
        assert_eq!(
            x.get("supports_image_detail_original").unwrap(),
            &Value::Bool(false)
        );
        // Enum values the editor offers for these keys are accepted too.
        let picked = CodexModelConfig {
            customs: vec![CodexCustomEntry {
                slug: "gw/pick".into(),
                display_name: None,
                context_window: None,
                base: "gpt-5.6-sol".into(),
                overrides: Map::from_iter([
                    ("tool_mode".into(), Value::String("direct".into())),
                    ("multi_agent_version".into(), Value::String("v1".into())),
                    ("web_search_tool_type".into(), Value::String("text".into())),
                ]),
            }],
            ..Default::default()
        };
        let p = expand_to_catalog(&picked, &snap());
        let p = find(&p, "gw/pick").expect("present");
        assert_eq!(p.get("tool_mode").unwrap(), "direct");
        assert_eq!(p.get("multi_agent_version").unwrap(), "v1");
        assert_eq!(p.get("web_search_tool_type").unwrap(), "text");
    }

    /// A non-boolean in a boolean slot answers `invalid type: string …, expected
    /// a boolean` and takes the whole catalog down with it.
    #[test]
    fn expand_drops_non_boolean_values_in_boolean_fields() {
        let config = CodexModelConfig {
            customs: vec![CodexCustomEntry {
                slug: "gw/b".into(),
                display_name: None,
                context_window: None,
                base: "gpt-5.6-sol".into(),
                overrides: Map::from_iter([
                    ("use_responses_lite".into(), Value::String("yes".into())),
                    ("supports_search_tool".into(), Value::Null),
                    (
                        "supports_reasoning_summary_parameter".into(),
                        Value::Bool(false),
                    ),
                    ("node_repl_disabled".into(), Value::String("true".into())),
                    ("node_repl_auto_review_required".into(), Value::Null),
                    (
                        "supports_reasoning_effort_updates".into(),
                        Value::String("yes".into()),
                    ),
                ]),
            }],
            ..Default::default()
        };
        let cat = expand_to_catalog(&config, &snap());
        let x = find(&cat, "gw/b").expect("present");
        assert_eq!(x.get("use_responses_lite").unwrap(), &Value::Bool(true));
        assert_eq!(x.get("supports_search_tool").unwrap(), &Value::Bool(true));
        // The node_repl pair keeps gpt-5.6-sol's own `false`s.
        assert_eq!(x.get("node_repl_disabled").unwrap(), &Value::Bool(false));
        assert_eq!(
            x.get("node_repl_auto_review_required").unwrap(),
            &Value::Bool(false)
        );
        // So does 0.156.1's `supports_reasoning_effort_updates`.
        assert_eq!(
            x.get("supports_reasoning_effort_updates").unwrap(),
            &Value::Bool(false)
        );
        // A real boolean still lands.
        assert_eq!(
            x.get("supports_reasoning_summary_parameter").unwrap(),
            &Value::Bool(false)
        );
    }

    /// codex parses `model_messages` strictly: 0.160.1 rejects the whole
    /// catalog for a number in its new `content_filter_guidance`, and a number
    /// in `persistent_instructions` / `instructions_template` or a string for
    /// the object itself already did on 0.159.3 (probed on both binaries). Such
    /// an override is dropped and the clone keeps its base's messages; a
    /// well-typed one, or `null`, still lands.
    #[test]
    fn expand_drops_a_model_messages_override_codex_would_reject() {
        let custom = |slug: &str, messages: Value| CodexCustomEntry {
            slug: slug.into(),
            display_name: None,
            context_window: None,
            base: "gpt-5.6-sol".into(),
            overrides: Map::from_iter([("model_messages".into(), messages)]),
        };
        let config = CodexModelConfig {
            customs: vec![
                custom(
                    "gw/guidance-number",
                    serde_json::json!({ "content_filter_guidance": 42 }),
                ),
                custom(
                    "gw/instructions-number",
                    serde_json::json!({ "persistent_instructions": 42 }),
                ),
                custom("gw/messages-string", Value::String("x".into())),
                custom(
                    "gw/guidance-text",
                    serde_json::json!({
                        "content_filter_guidance": "Explain the block briefly.",
                        "persistent_instructions": null
                    }),
                ),
                custom("gw/messages-null", Value::Null),
            ],
            ..Default::default()
        };
        let snapshot = snap();
        let base_messages = snapshot
            .iter()
            .find(|m| m.get("slug").and_then(Value::as_str) == Some("gpt-5.6-sol"))
            .and_then(|m| m.get("model_messages"))
            .cloned()
            .expect("gpt-5.6-sol ships model_messages");
        let cat = expand_to_catalog(&config, &snapshot);
        for slug in [
            "gw/guidance-number",
            "gw/instructions-number",
            "gw/messages-string",
        ] {
            let x = find(&cat, slug).expect("present");
            assert_eq!(x.get("model_messages"), Some(&base_messages), "{slug}");
        }
        let x = find(&cat, "gw/guidance-text").expect("present");
        assert_eq!(
            x["model_messages"]["content_filter_guidance"],
            Value::String("Explain the block briefly.".into())
        );
        let x = find(&cat, "gw/messages-null").expect("present");
        assert_eq!(x.get("model_messages"), Some(&Value::Null));
    }

    /// codex 0.170's new `model_messages` text (Apps and plugin wording, two
    /// incremental-tools strings) is strict there and ignored by 0.166, so a
    /// catalog saved under 0.166 may carry anything in it. Rebuilt for 0.170,
    /// a mistyped one would reject the whole catalog (probed), so the
    /// override is dropped for the base's; strings and `null` stay.
    #[test]
    fn expand_checks_the_model_messages_text_codex_0_170_added() {
        let bad = [
            serde_json::json!({ "apps": { "usage_instructions": 42 } }),
            serde_json::json!({ "apps": "x" }),
            serde_json::json!({ "plugins": { "generic": { "intro": 42 } } }),
            serde_json::json!({ "plugins": { "selected": { "closing": false } } }),
            serde_json::json!({ "plugins": { "recommendations": { "intro": [] } } }),
            serde_json::json!({ "plugins": { "selected": "x" } }),
            serde_json::json!({ "plugins": 1 }),
            serde_json::json!({
                "tools": { "incremental_tools": { "exec_tools_update_hint": 42 } }
            }),
            serde_json::json!({ "tools": { "incremental_tools": 1 } }),
        ];
        let good = [
            serde_json::json!({ "apps": null }),
            serde_json::json!({ "apps": { "usage_instructions": null } }),
            serde_json::json!({ "apps": { "usage_instructions": "Use apps." } }),
            serde_json::json!({
                "plugins": {
                    "generic": { "intro": "i", "usage_instructions": null },
                    "selected": { "apps": "a", "mcp_servers": "m", "omitted": "o" },
                    "recommendations": null
                }
            }),
            serde_json::json!({
                "tools": {
                    "incremental_tools": {
                        "exec_tools_update_hint": "h",
                        "exec_tools_removed_definitions_header": null
                    }
                }
            }),
        ];
        for value in bad {
            assert!(
                !sanitized_override("model_messages", &value, None),
                "{value} must be dropped"
            );
        }
        for value in good {
            assert!(
                sanitized_override("model_messages", &value, None),
                "{value} must be kept"
            );
        }
    }

    /// codex 0.177's `persistent_turn_budget` (the `persistent` effort's
    /// instructions) is strict there and ignored by 0.172: a table that is not
    /// one, or a number in its text, rejects the whole catalog (probed).
    #[test]
    fn expand_checks_the_persistent_turn_budget_text_codex_0_177_added() {
        for value in [
            serde_json::json!({ "persistent_turn_budget": "x" }),
            serde_json::json!({ "persistent_turn_budget": { "instructions": 42 } }),
            serde_json::json!({ "persistent_turn_budget": { "deadline_template": [] } }),
        ] {
            assert!(
                !sanitized_override("model_messages", &value, None),
                "{value} must be dropped"
            );
        }
        // The bundled GPT-6.3 Astra's own messages pass as they are.
        let astra = snap()
            .into_iter()
            .find(|m| slug_of(m) == Some("gpt-6.3-astra"))
            .expect("present");
        let messages = &astra["model_messages"];
        assert!(messages["persistent_turn_budget"]["instructions"].is_string());
        assert!(sanitized_override("model_messages", messages, None));
        assert!(sanitized_override(
            "model_messages",
            &serde_json::json!({ "persistent_turn_budget": null }),
            None
        ));
    }

    #[test]
    fn default_slug_prefers_explicit_then_custom_then_official() {
        let s = snap();
        let cfg = CodexModelConfig {
            customs: vec![CodexCustomEntry {
                slug: "mine".into(),
                display_name: None,
                context_window: None,
                base: "gpt-5.6-sol".into(),
                overrides: Map::new(),
            }],
            excluded_officials: Vec::new(),
            default: Some("gpt-5.5".into()),
            catalog: None,
        };
        assert_eq!(default_slug(&cfg, &s).as_deref(), Some("gpt-5.5"));
        // Explicit naming an absent model → first custom.
        let cfg2 = CodexModelConfig {
            default: Some("zzz".into()),
            ..cfg.clone()
        };
        assert_eq!(default_slug(&cfg2, &s).as_deref(), Some("mine"));
        // No custom, no default → codex's own first listable official (not
        // hidden): GPT-6.3 Astra since 0.177.
        let cfg3 = CodexModelConfig::default();
        assert_eq!(default_slug(&cfg3, &s).as_deref(), Some("gpt-6.3-astra"));
    }

    #[test]
    fn parse_new_legacy_and_bare_slug() {
        // New shape.
        let cfg = parse_model_config(Some(
            r#"{"customs":[{"slug":"a","base":"gpt-5.5"}],"excludedOfficials":["gpt-5.2"],"default":"a"}"#,
        ));
        assert_eq!(cfg.customs.len(), 1);
        assert_eq!(cfg.excluded_officials, vec!["gpt-5.2"]);
        assert_eq!(cfg.default.as_deref(), Some("a"));
        // Legacy {models} → customs.
        let legacy = parse_model_config(Some(
            r#"{"models":[{"slug":"x","base":"gpt-5.4","overrides":{"description":"d"}}],"default":"x"}"#,
        ));
        assert_eq!(legacy.customs.len(), 1);
        assert_eq!(legacy.customs[0].slug, "x");
        assert!(legacy.excluded_officials.is_empty());
        // Legacy bare slug.
        let bare = parse_model_config(Some("gpt-5.9"));
        assert_eq!(bare.customs.len(), 1);
        assert_eq!(bare.customs[0].slug, "gpt-5.9");
        assert_eq!(bare.customs[0].base, "gpt-5.9");
        assert_eq!(bare.default.as_deref(), Some("gpt-5.9"));
        // Blank / empty object → feature off.
        let off = |raw| is_effectively_empty(&parse_model_config(raw), &snap());
        assert!(off(None));
        assert!(off(Some("   ")));
        assert!(off(Some("{}")));
        assert!(off(Some(r#"{"customs":[]}"#)));
    }

    #[test]
    fn config_round_trips_canonically() {
        let raw = r#"{"customs":[{"slug":"a","displayName":"A","base":"gpt-5.5","overrides":{"description":"x"}}],"excludedOfficials":["gpt-5.2"],"default":"a"}"#;
        let cfg = parse_model_config(Some(raw));
        let reserialized = serde_json::to_string(&cfg).unwrap();
        assert_eq!(parse_model_config(Some(&reserialized)), cfg);
    }

    #[test]
    fn import_splits_officials_customs_and_infers_exclusions() {
        let s = snap();
        // A foreign catalog that kept only gpt-5.5 + one custom gateway model.
        // The gateway model clones the *clone base* import will assign it, so
        // its description is the only field that genuinely differs — and the
        // test keeps that meaning across catalog refreshes, which move which
        // model is highest-priority.
        let base_slug = fallback_base_slug(&s).expect("snapshot has a clone base");
        let base_model = s
            .iter()
            .find(|m| slug_of(m) == Some(base_slug.as_str()))
            .cloned()
            .unwrap();
        let mut gw = base_model.as_object().unwrap().clone();
        gw.insert("slug".into(), Value::String("gw/opus".into()));
        // A field that genuinely differs from the clone base (its own description),
        // so import must capture it as an override.
        gw.insert("description".into(), Value::String("My private gateway".into()));
        let kept = s
            .iter()
            .find(|m| slug_of(m) == Some("gpt-5.5"))
            .cloned()
            .unwrap();
        let foreign = serde_json::json!({"models": [kept, Value::Object(gw)]});

        let cfg = import_catalog(&foreign, Some("gpt-5.5"), &s);
        // The gateway model became a custom.
        assert_eq!(cfg.customs.len(), 1);
        assert_eq!(cfg.customs[0].slug, "gw/opus");
        assert_eq!(cfg.customs[0].base, base_slug);
        assert_eq!(
            cfg.customs[0].overrides.get("description").unwrap(),
            "My private gateway"
        );
        // Every listable official except the kept gpt-5.5 is inferred-excluded.
        assert!(cfg.excluded_officials.iter().any(|x| x == "gpt-5.6-sol"));
        assert!(!cfg.excluded_officials.iter().any(|x| x == "gpt-5.5"));
        // Hidden official is never inferred-excluded.
        assert!(!cfg.excluded_officials.iter().any(|x| x == "codex-auto-review"));
        assert_eq!(cfg.default.as_deref(), Some("gpt-5.5"));

        // Round-trip: expanding reproduces gpt-5.5 + the custom, drops the
        // listable officials the foreign catalog left out…
        let cat = expand_to_catalog(&cfg, &s);
        assert!(find(&cat, "gpt-5.5").is_some());
        assert!(find(&cat, "gw/opus").is_some());
        assert!(find(&cat, "gpt-5.2").is_none());
        // …while hidden ones survive: they were never inferred-excluded, and
        // expansion would keep them regardless (they back codex internals).
        assert!(find(&cat, "gpt-daybreak-blue-latest").is_some());
        assert!(find(&cat, "codex-auto-review").is_some());
    }
}
