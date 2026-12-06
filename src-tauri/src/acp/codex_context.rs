//! Which of codex's usage reports read the context window: the sorting lives
//! in `codeg_history::acp::codex_context` (the history parser shares it); the
//! live path's hosted-web-search check stays here, beside `air_contract`.

pub use codeg_history::acp::codex_context::*;

use serde_json::Value;

/// Whether a codex-acp tool call's `rawInput` is a hosted web search. Through
/// 1.13.x codex-acp passed the app-server item's own `type` through
/// (`createWebSearchRawInput`); 2.0.0 sends codeg (an AIR client) only
/// `{query, action}` — see `air_contract::is_codex_web_search_input`, which
/// reads both.
pub(crate) fn is_web_search_input(raw_input: Option<&Value>) -> bool {
    crate::acp::air_contract::is_codex_web_search_input(raw_input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_web_search_is_recognized_by_its_item_type() {
        let search = serde_json::json!({
            "type": "webSearch",
            "id": "ws_1",
            "query": "q",
            "action": {"type": "search", "query": "q"},
        });
        assert!(is_web_search_input(Some(&search)));
        // codex-acp's other `kind: "search"` calls carry no such type: a fuzzy
        // file search sends `{query}`, an `rg` it ran sends no `rawInput`.
        assert!(!is_web_search_input(Some(&serde_json::json!({"query": "q"}))));
        assert!(!is_web_search_input(None));
    }
}
