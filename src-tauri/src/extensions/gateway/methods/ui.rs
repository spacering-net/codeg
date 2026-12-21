//! The interface methods (plan §6.2 `ui/*`, §8.1, §8.2).
//!
//! Owner after wave 0: M3. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.
//!
//! `ui/openPanel` is checked here against the caller's own manifest and sent
//! to the clients. The three notifications go to the contribution store,
//! committed for the calling activation; the store checks what they name
//! (declared, sizes, patch rules), and the gateway logs a refusal.

use codeg_extension::api::ui::OpenPanelParams;
use codeg_extension::api::EmptyResult;
use codeg_extension::contrib::{
    NavBadgeUpdate, OpenPanelRequest, PanelPost, StatusBarItemUpdate, OPEN_PANEL_EVENT,
};
use codeg_extension::ids::PanelKey;
use codeg_extension::{ExtError, ExtResult};

use crate::extensions::gateway::MethodContext;
use crate::web::event_bridge::emit_event;

/// `ui/openPanel`. Asks the clients to open one of the caller's panels: `extensions://open-panel`.
///
/// The panel must be one the caller's manifest declares, and `placement`,
/// when given, one of its placements. Errors: `invalid_params` otherwise.
pub async fn open_panel(cx: &MethodContext<'_>, params: OpenPanelParams) -> ExtResult<EmptyResult> {
    let panel = cx
        .active
        .manifest
        .contributes
        .panels
        .iter()
        .find(|declared| declared.id.as_str() == params.panel)
        .ok_or_else(|| {
            ExtError::invalid_params(format!("the manifest declares no panel {:?}", params.panel))
        })?;
    if let Some(placement) = params.placement {
        if !panel.has_placement(placement) {
            return Err(ExtError::invalid_params(format!(
                "panel {:?} cannot open in the {placement:?} placement",
                params.panel
            )));
        }
    }
    emit_event(
        &cx.deps.services.emitter,
        OPEN_PANEL_EVENT,
        OpenPanelRequest {
            key: PanelKey::new(cx.instance().clone(), params.panel),
            placement: params.placement,
            folder_id: params.folder_id,
        },
    );
    Ok(EmptyResult {})
}

/// `ui/panelPost`: hands the post to `ContributionStore::commit_panel_post` for the calling activation.
pub fn panel_post(cx: &MethodContext<'_>, params: PanelPost) -> ExtResult<()> {
    cx.deps
        .contributions
        .commit_panel_post(cx.activation(), params)
}

/// `ui/statusBar`: `ContributionStore::commit_status_bar` for the calling activation.
pub fn status_bar(cx: &MethodContext<'_>, params: StatusBarItemUpdate) -> ExtResult<()> {
    cx.deps
        .contributions
        .commit_status_bar(cx.activation(), params)
}

/// `ui/navBadge`: `ContributionStore::commit_nav_badge` for the calling activation.
pub fn nav_badge(cx: &MethodContext<'_>, params: NavBadgeUpdate) -> ExtResult<()> {
    cx.deps
        .contributions
        .commit_nav_badge(cx.activation(), params)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use codeg_extension::api::ui::OpenPanelParams;
    use codeg_extension::contrib::{
        ContributionDelta, DeltaChange, NavBadgeUpdate, OpenPanelRequest, PanelPost, PanelSpec,
        PanelStatePatch, StatusBarItemUpdate, CONTRIBUTIONS_DELTA_EVENT, OPEN_PANEL_EVENT,
    };
    use codeg_extension::ids::{ActivationRef, PanelKey};
    use codeg_extension::manifest::{Manifest, PanelPlacement};
    use codeg_extension::runtime::ActivationSource;
    use codeg_extension::testing::instance;
    use codeg_extension::ExtErrorCode;
    use serde_json::{json, Map, Value};

    use crate::extensions::gateway::testkit::{fixture, GatewayFixture};
    use crate::web::event_bridge::WebEvent;

    /// A manifest declaring the declarative panel `board` (page and
    /// workspace, with a navigation badge) and the status bar item `count`.
    fn manifest_with_ui(id: &str) -> Arc<Manifest> {
        let value = json!({
            "format": 1,
            "id": id,
            "version": "1.0.0",
            "codeg": ">=0.0.0",
            "api": 1,
            "title": { "en": id },
            "runtime": { "node": ">=20", "main": "dist/index.js" },
            "contributes": {
                "panels": [{
                    "id": "board",
                    "title": { "en": "Board" },
                    "placements": ["page", "workspace"],
                    "nav": { "badge": true },
                    "ui": "declarative"
                }],
                "statusBar": [{ "id": "count" }]
            }
        });
        Arc::new(serde_json::from_value(value).expect("a manifest with UI contributions"))
    }

    /// Activates `ext` and republishes it (same activation) with
    /// [`manifest_with_ui`].
    fn activate_with_ui(fx: &GatewayFixture, ext: &str) -> ActivationRef {
        let activation = fx.activate(ext, &[]);
        let mut active = (**fx
            .activations
            .current()
            .get(&activation.instance)
            .expect("published"))
        .clone();
        active.manifest = manifest_with_ui(activation.instance.extension_id().as_str());
        fx.activations.activate(active);
        activation
    }

    /// A one-element json-render spec.
    fn spec() -> PanelSpec {
        let mut elements = Map::new();
        elements.insert(
            "main".to_owned(),
            json!({ "type": "Text", "props": { "text": "Board" } }),
        );
        PanelSpec {
            root: "main".to_owned(),
            elements,
            state: None,
        }
    }

    fn events(rx: &mut tokio::sync::broadcast::Receiver<WebEvent>, channel: &str) -> Vec<Value> {
        let mut found = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if event.channel == channel {
                found.push((*event.payload).clone());
            }
        }
        found
    }

    fn deltas(rx: &mut tokio::sync::broadcast::Receiver<WebEvent>) -> Vec<ContributionDelta> {
        events(rx, CONTRIBUTIONS_DELTA_EVENT)
            .into_iter()
            .map(|payload| serde_json::from_value(payload).expect("a delta"))
            .collect()
    }

    #[tokio::test]
    async fn methods_ui_open_panel_emits_open_panel_for_own_panel() {
        // open_panel for a declared panel emits extensions://open-panel with key ext:<instance>:<panel>; an undeclared panel is invalid_params.
        let fx = fixture().await;
        let activation = activate_with_ui(&fx, "acme.board");
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let mut rx = fx.state.event_broadcaster.subscribe();

        super::open_panel(
            &cx,
            OpenPanelParams {
                panel: "board".to_owned(),
                placement: Some(PanelPlacement::Workspace),
                folder_id: Some("4".to_owned()),
            },
        )
        .await
        .expect("open the own panel");
        let sent: Vec<OpenPanelRequest> = events(&mut rx, OPEN_PANEL_EVENT)
            .into_iter()
            .map(|payload| serde_json::from_value(payload).expect("an open-panel request"))
            .collect();
        assert_eq!(
            sent,
            vec![OpenPanelRequest {
                key: PanelKey::new(instance("acme.board"), "board"),
                placement: Some(PanelPlacement::Workspace),
                folder_id: Some("4".to_owned()),
            }]
        );
        assert_eq!(sent[0].key.to_string(), "ext:acme.board:board");

        let undeclared = super::open_panel(
            &cx,
            OpenPanelParams {
                panel: "other".to_owned(),
                placement: None,
                folder_id: None,
            },
        )
        .await
        .expect_err("an undeclared panel");
        assert!(undeclared.is(ExtErrorCode::InvalidParams));

        // Another instance cannot open this instance's panel: its own
        // manifest declares none.
        let other = fx.activate("acme.other", &[]);
        let other_call = fx.call(&other);
        let other_cx = fx.method_cx(&other_call);
        let foreign = super::open_panel(
            &other_cx,
            OpenPanelParams {
                panel: "board".to_owned(),
                placement: None,
                folder_id: None,
            },
        )
        .await
        .expect_err("not its panel");
        assert!(foreign.is(ExtErrorCode::InvalidParams));
        assert!(
            events(&mut rx, OPEN_PANEL_EVENT).is_empty(),
            "refused requests send nothing"
        );
    }

    #[tokio::test]
    async fn methods_ui_panel_post_commits_for_calling_activation() {
        // panel_post commits through the store with the call's activation (never a panel of another instance).
        let fx = fixture().await;
        let board = activate_with_ui(&fx, "acme.board");
        let other = fx.activate("acme.other", &[]);
        let mut rx = fx.state.event_broadcaster.subscribe();

        let mut patch = Map::new();
        patch.insert("/count".to_owned(), json!(3));
        let call = fx.call(&board);
        super::panel_post(
            &fx.method_cx(&call),
            PanelPost {
                panel: "board".to_owned(),
                spec: Some(spec()),
                state: Some(PanelStatePatch(patch.clone())),
            },
        )
        .expect("commit the post");

        let other_call = fx.call(&other);
        assert!(
            super::panel_post(
                &fx.method_cx(&other_call),
                PanelPost {
                    panel: "board".to_owned(),
                    spec: None,
                    state: Some(PanelStatePatch(patch)),
                },
            )
            .is_err(),
            "another instance cannot post to this instance's panel"
        );

        let committed = deltas(&mut rx);
        let posts: Vec<&ContributionDelta> = committed
            .iter()
            .filter(|delta| matches!(delta.change, DeltaChange::PanelPost { .. }))
            .collect();
        assert!(!posts.is_empty(), "the caller's post is committed");
        for post in posts {
            assert_eq!(
                post.instance,
                instance("acme.board"),
                "only the caller's own panel changes"
            );
            match &post.change {
                DeltaChange::PanelPost {
                    activation, panel, ..
                } => {
                    assert_eq!(activation, &board.activation);
                    assert_eq!(panel, "board");
                }
                other => panic!("unexpected change {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn methods_ui_status_bar_and_nav_badge_commit() {
        // status_bar and nav_badge reach the store's commits.
        let fx = fixture().await;
        let board = activate_with_ui(&fx, "acme.board");
        let call = fx.call(&board);
        let cx = fx.method_cx(&call);
        let mut rx = fx.state.event_broadcaster.subscribe();

        super::status_bar(
            &cx,
            StatusBarItemUpdate {
                id: "count".to_owned(),
                text: "3".to_owned(),
                compact_text: None,
                icon: Some("bug".to_owned()),
                tone: None,
                tooltip: None,
                command: None,
                hidden: false,
            },
        )
        .expect("commit the status bar item");
        super::nav_badge(
            &cx,
            NavBadgeUpdate {
                panel: "board".to_owned(),
                count: Some(5),
                tone: None,
            },
        )
        .expect("commit the badge");

        let committed = deltas(&mut rx);
        let status = committed
            .iter()
            .find_map(|delta| match &delta.change {
                DeltaChange::StatusBar {
                    activation, item, ..
                } => Some((delta.instance.clone(), activation.clone(), item.clone())),
                _ => None,
            })
            .expect("a status bar delta");
        assert_eq!(status.0, instance("acme.board"));
        assert_eq!(status.1, board.activation);
        assert_eq!(status.2.id, "count");
        assert_eq!(status.2.text, "3");

        let badge = committed
            .iter()
            .find_map(|delta| match &delta.change {
                DeltaChange::NavBadge {
                    activation, badge, ..
                } => Some((delta.instance.clone(), activation.clone(), badge.clone())),
                _ => None,
            })
            .expect("a navigation badge delta");
        assert_eq!(badge.0, instance("acme.board"));
        assert_eq!(badge.1, board.activation);
        assert_eq!(badge.2.panel, "board");
        assert_eq!(badge.2.count, 5);
    }
}
