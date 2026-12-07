//! The interface methods (plan §6.2 `ui/*`, §8.1, §8.2).
//!
//! Owner after wave 0: M3. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.

use codeg_extension::api::ui::OpenPanelParams;
use codeg_extension::api::EmptyResult;
use codeg_extension::contrib::{NavBadgeUpdate, PanelPost, StatusBarItemUpdate};
use codeg_extension::{ExtError, ExtResult};

use crate::extensions::gateway::MethodContext;

/// `ui/openPanel`. Asks the clients to open one of the caller's panels: `extensions://open-panel`.
pub async fn open_panel(cx: &MethodContext<'_>, params: OpenPanelParams) -> ExtResult<EmptyResult> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

/// `ui/panelPost`: hands the post to `ContributionStore::commit_panel_post` for the calling activation.
pub fn panel_post(cx: &MethodContext<'_>, params: PanelPost) -> ExtResult<()> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

/// `ui/statusBar`: `ContributionStore::commit_status_bar` for the calling activation.
pub fn status_bar(cx: &MethodContext<'_>, params: StatusBarItemUpdate) -> ExtResult<()> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

/// `ui/navBadge`: `ContributionStore::commit_nav_badge` for the calling activation.
pub fn nav_badge(cx: &MethodContext<'_>, params: NavBadgeUpdate) -> ExtResult<()> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "M3: pending"]
    async fn methods_ui_open_panel_emits_open_panel_for_own_panel() {
        // open_panel for a declared panel emits extensions://open-panel with key ext:<instance>:<panel>; an undeclared panel is invalid_params.
    }

    #[tokio::test]
    #[ignore = "M3: pending"]
    async fn methods_ui_panel_post_commits_for_calling_activation() {
        // panel_post commits through the store with the call's activation (never a panel of another instance).
    }

    #[tokio::test]
    #[ignore = "M3: pending"]
    async fn methods_ui_status_bar_and_nav_badge_commit() {
        // status_bar and nav_badge reach the store's commits.
    }
}
