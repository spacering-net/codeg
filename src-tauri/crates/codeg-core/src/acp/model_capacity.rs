//! A model's context capacity by its resolved id: what a model choice shows
//! before the agent has reported a window, and what an automatic account
//! switch compares (DESIGN §5C).
//!
//! Nothing here is a table of its own. Codex models come from Codex's catalog
//! ([`super::codex_model_catalog`]: the file a home is pointed at, else the
//! bundled snapshot), counted as Codex counts them, so the figure equals the
//! `modelContextWindow` it reports live. Any other id, Claude's `[1m]`
//! variants included, goes to the history gauges' rule
//! ([`infer_context_window_max_tokens`]). `None`: unknown.

use std::sync::OnceLock;

use codeg_history::parsers::infer_context_window_max_tokens;
use serde_json::Value;

use super::codex_model_catalog::bundled_snapshot_models;

/// Codex's `effective_context_window_percent` when an entry has none.
const DEFAULT_PERCENT: u64 = 95;

/// The context window of one Codex catalog entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexWindow {
    slug: String,
    size: u64,
    max: Option<u64>,
    /// How much of it Codex uses.
    percent: u64,
}

impl CodexWindow {
    fn read(entry: &Value) -> Option<Self> {
        let number = |key: &str| {
            entry
                .get(key)
                .and_then(Value::as_u64)
                .filter(|value| *value > 0)
        };
        let max = number("max_context_window");
        Some(Self {
            slug: entry.get("slug")?.as_str()?.to_owned(),
            size: number("context_window").or(max)?,
            max,
            percent: number("effective_context_window_percent").unwrap_or(DEFAULT_PERCENT),
        })
    }

    /// The tokens Codex uses of it (`ModelInfo::usable_context_window`), with
    /// the user's `model_context_window` in place of the entry's, up to its
    /// maximum.
    fn usable(&self, configured: Option<u64>) -> u64 {
        let size = configured.map_or(self.size, |size| self.max.map_or(size, |max| size.min(max)));
        percent_of(size, self.percent)
    }
}

fn percent_of(size: u64, percent: u64) -> u64 {
    size.saturating_mul(percent) / 100
}

/// The windows of a `model_catalog_json` file; empty when it can't be read.
pub fn codex_catalog(text: &[u8]) -> Vec<CodexWindow> {
    serde_json::from_slice::<Value>(text)
        .ok()
        .as_ref()
        .and_then(|catalog| catalog.get("models"))
        .and_then(Value::as_array)
        .map(|models| models.iter().filter_map(CodexWindow::read).collect())
        .unwrap_or_default()
}

/// The context capacity of `model`, in tokens.
pub fn context_window(model: &str) -> Option<u64> {
    codex_context_window(model, &[], None)
}

/// The same in a Codex home whose catalog file holds `catalog` (empty without
/// one) and whose `model_context_window` is `configured`, which Codex applies
/// to every model.
pub fn codex_context_window(
    model: &str,
    catalog: &[CodexWindow],
    configured: Option<u64>,
) -> Option<u64> {
    let entry = catalog
        .iter()
        .chain(bundled())
        .find(|entry| entry.slug == model);
    match (entry, configured) {
        (Some(entry), _) => Some(entry.usable(configured)),
        (None, Some(size)) => Some(percent_of(size, DEFAULT_PERCENT)),
        (None, None) => infer_context_window_max_tokens(Some(model)),
    }
}

fn bundled() -> &'static [CodexWindow] {
    static BUNDLED: OnceLock<Vec<CodexWindow>> = OnceLock::new();
    BUNDLED.get_or_init(|| {
        bundled_snapshot_models()
            .iter()
            .filter_map(CodexWindow::read)
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn codex_models_have_the_window_codex_reports() {
        // As the 0.179.0 recordings' `modelContextWindow` has them.
        assert_eq!(context_window("gpt-5.6-luna"), Some(258_400));
        assert_eq!(context_window("gpt-6.2-sol"), Some(475_000));
    }

    #[test]
    fn claude_models_have_their_lane() {
        assert_eq!(context_window("claude-opus-5-5"), Some(1_000_000));
        assert_eq!(context_window("claude-sonnet-4-6"), Some(200_000));
        assert_eq!(context_window("claude-sonnet-4-6[1m]"), Some(1_000_000));
        assert_eq!(context_window("claude-opus-4-6-1m"), Some(1_000_000));
    }

    #[test]
    fn an_unknown_model_has_none() {
        assert_eq!(context_window("my-gateway-model"), None);
        assert_eq!(context_window(""), None);
    }

    #[test]
    fn a_homes_catalog_comes_before_the_bundled_one() {
        let text = json!({ "models": [
            { "slug": "gpt-5.6-luna", "context_window": 100_000 },
            {
                "slug": "my-gateway-model",
                "context_window": 400_000,
                "effective_context_window_percent": 90,
            },
            { "slug": "no-window" },
        ] })
        .to_string();
        let catalog = codex_catalog(text.as_bytes());
        let window = |model| codex_context_window(model, &catalog, None);
        assert_eq!(window("gpt-5.6-luna"), Some(95_000));
        assert_eq!(window("my-gateway-model"), Some(360_000));
        assert_eq!(window("gpt-6.2-sol"), Some(475_000));
        assert_eq!(window("no-window"), None);
        assert!(codex_catalog(b"not json").is_empty());
    }

    #[test]
    fn the_users_setting_wins_up_to_the_models_maximum() {
        let window = |model, size| codex_context_window(model, &[], Some(size));
        assert_eq!(window("gpt-5.6-luna", 200_000), Some(190_000));
        assert_eq!(window("my-gateway-model", 1_000_000), Some(950_000));
        // The bundled maximum is 872000.
        assert_eq!(window("gpt-5.6-luna", 2_000_000), Some(828_400));
    }
}
