//! The models.dev catalog snapshot compiled into codeg, in the slim shape
//! `codeg_lib`'s `acp::opencode_catalog` (which re-exports these at their old
//! path) serves — read here too, by the OpenCode history parser, for the
//! context window of a model its own catalog does not size.

use serde::{Deserialize, Serialize};

/// Snapshot bundled at build time so the catalog works fully offline. Generated
/// from the live models.dev API, already normalized to [`CatalogProvider`].
pub const BUNDLED_SNAPSHOT: &str = include_str!("../../../../resources/opencode/models-dev.json");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogModel {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub tool_call: bool,
    #[serde(default)]
    pub context: Option<u64>,
    #[serde(default)]
    pub cost_in: Option<f64>,
    #[serde(default)]
    pub cost_out: Option<f64>,
    #[serde(default)]
    pub cost_cache_read: Option<f64>,
    #[serde(default)]
    pub cost_cache_write: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogProvider {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub npm: Option<String>,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub doc: Option<String>,
    /// `"api"` or `"oauth"`.
    pub auth_kind: String,
    #[serde(default)]
    pub models: Vec<CatalogModel>,
}

/// The snapshot compiled into the binary. Always available; the last-resort
/// fallback when both the network and the on-disk cache are unavailable.
pub fn bundled_catalog() -> Vec<CatalogProvider> {
    serde_json::from_str::<Vec<CatalogProvider>>(BUNDLED_SNAPSHOT).unwrap_or_default()
}
