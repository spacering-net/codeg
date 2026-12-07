//! `ui/*`: what every extension may do to its own UI.
//!
//! - `ui/openPanel` (a request) asks the Codeg windows to open one of the
//!   extension's panels; the frontend gets [`crate::contrib::OPEN_PANEL_EVENT`].
//! - `ui/panelPost`, `ui/statusBar` and `ui/navBadge` (notifications) set the
//!   UI state the frontend draws; their params are defined with the
//!   contributions snapshot they feed: [`crate::contrib::PanelPost`],
//!   [`crate::contrib::StatusBarItemUpdate`],
//!   [`crate::contrib::NavBadgeUpdate`].
//!
//! The gateway (stream M3) checks that the panel, item or badge is one the
//! extension's manifest declares; a notification naming anything else is
//! dropped with a log line.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::manifest::PanelPlacement;

/// Params of `ui/openPanel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OpenPanelParams {
    /// The panel's `id` in the manifest.
    pub panel: String,
    /// Where to open it (one of its placements); omitted = its first one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<PanelPlacement>,
    /// For the `workspace` placement: the folder whose side panel shows it;
    /// omitted = the folder the window shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ui_open_panel_params_wire_form() {
        let params: OpenPanelParams =
            serde_json::from_value(json!({ "panel": "board", "placement": "page" }))
                .expect("deserialize");
        assert_eq!(params.placement, Some(PanelPlacement::Page));
        assert_eq!(
            serde_json::to_value(&params).expect("serialize"),
            json!({ "panel": "board", "placement": "page" })
        );
        assert!(serde_json::from_value::<OpenPanelParams>(json!({
            "panel": "board",
            "placement": "sidebar"
        }))
        .is_err());
    }
}
