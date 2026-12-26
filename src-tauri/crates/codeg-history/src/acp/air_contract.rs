//! Readers of the `_meta.jetbrains.air` keys an ACP adapter may put its
//! extensions under.
//!
//! claude-agent-acp 0.82.0 and codex-acp 2.0.0 moved their top-level `_meta`
//! keys there (the permission presentation record, the goal, the compaction
//! record, …) and send the old spelling to no client; older adapters and other
//! agents still write the old one, so the readers take both. Claude Code and
//! Codex themselves are driven natively: what still arrives this way comes from
//! a custom agent running one of those adapters.

use serde_json::{Map, Value};

/// `_meta.jetbrains.air.<key>`, wherever the adapter put its AIR payload.
///
/// The envelope's `version` is deliberately NOT required here. The adapters
/// write it next to every payload, but on a tool call the merge filter drops
/// it from any update after the first (it never changes), so a `backgrounded`
/// marker legitimately arrives as `{"jetbrains":{"air":{"asyncTasks":…}}}`.
/// Records whose SHAPE is versioned (`sessionFailure`, `recommendedValue`)
/// keep their own version checks at their readers.
pub fn air_meta_value<'a>(
    meta: Option<&'a Map<String, Value>>,
    key: &str,
) -> Option<&'a Value> {
    meta?.get("jetbrains")?.get("air")?.get(key)
}

/// A moved session-level key: the legacy top-level spelling first (what every
/// adapter before claude 0.82.0 / codex 2.0.0 writes, and what one resolved
/// off PATH may still write), then the AIR namespace.
pub fn legacy_or_air<'a>(
    meta: Option<&'a Map<String, Value>>,
    key: &str,
) -> Option<&'a Value> {
    meta.and_then(|m| m.get(key))
        .or_else(|| air_meta_value(meta, key))
}

/// The permission presentation record of a `session/request_permission`, from
/// wherever this adapter version put it — `_meta.permission` through claude
/// 0.81 / codex 1.13, `_meta.jetbrains.air.permission` from claude 0.82.0 /
/// codex 2.0.0 (which send the old key to no client).
pub fn permission_record(meta: Option<&Map<String, Value>>) -> Option<&Value> {
    legacy_or_air(meta, "permission")
}

/// An option's `_meta` with codex's option-level presentation record (MCP
/// elicitation options only) copied back to `_meta.permission`, where the
/// permission card reads it. A no-op when the legacy key is present.
pub fn normalize_permission_option_meta(meta: Option<&Map<String, Value>>) -> Option<Value> {
    let meta = meta?;
    let mut out = meta.clone();
    if !out.contains_key("permission") {
        if let Some(record) = air_meta_value(Some(meta), "permission") {
            out.insert("permission".to_string(), record.clone());
        }
    }
    Some(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(value: Value) -> Map<String, Value> {
        value.as_object().cloned().expect("object")
    }

    #[test]
    fn moved_session_keys_read_the_legacy_spelling_first() {
        let legacy = obj(
            json!({"permission": {"title": "old"}, "jetbrains": {"air": {"permission": {"title": "new"}}}}),
        );
        assert_eq!(permission_record(Some(&legacy)).unwrap()["title"], "old");
        let air =
            obj(json!({"jetbrains": {"air": {"version": 1, "permission": {"title": "new"}}}}));
        assert_eq!(permission_record(Some(&air)).unwrap()["title"], "new");
        assert!(permission_record(None).is_none());
    }

    #[test]
    fn option_permission_record_is_copied_to_the_legacy_key() {
        let air = obj(
            json!({"jetbrains": {"air": {"version": 1, "permission": {"version": 1, "description": "Run"}}}}),
        );
        let normalized = normalize_permission_option_meta(Some(&air)).unwrap();
        assert_eq!(normalized["permission"]["description"], "Run");
        assert_eq!(
            normalized["jetbrains"]["air"]["permission"]["description"],
            "Run"
        );
        let legacy = obj(json!({"permission": {"version": 1, "description": "old"}}));
        assert_eq!(
            normalize_permission_option_meta(Some(&legacy)).unwrap()["permission"]["description"],
            "old"
        );
        assert!(normalize_permission_option_meta(None).is_none());
    }

}
