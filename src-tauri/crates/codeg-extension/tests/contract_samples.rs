//! Every sample under `schema/samples/` reads as its Rust type and writes back
//! byte-for-byte the same JSON value: the samples the SDK, the iframe bridge
//! and the frontend test against are exactly what this crate produces.

use std::collections::BTreeSet;
use std::path::PathBuf;

use codeg_extension::api::conversations::{
    CreateConversationResult, SendPromptParams, SendPromptResult,
};
use codeg_extension::api::logging::LogParams;
use codeg_extension::api::storage::SettingsValues;
use codeg_extension::api::{CallSurface, EmptyParams, HostCall, Method};
use codeg_extension::capability::HookEvent;
use codeg_extension::contrib::{
    ContributionDelta, ContributionDeltas, ContributionSnapshot, ContributionsChanged, DeltaChange,
    ExtensionNotification, NavBadgeUpdate, OpenPanelRequest, PanelPost, StatusBarItemUpdate,
};
use codeg_extension::error::ExtErrorCode;
use codeg_extension::events::ExtensionEvent;
use codeg_extension::frame::{
    window_method, FrameActionParams, FrameBootstrap, FrameContext, FrameFileDragParams,
    FrameReadyParams, FrameRequestParams, FrameResizeParams, FrameRevokedParams,
    FrameWatchFileDragParams, FrameWindowMessage, OpenUrlParams, OpenUrlResult,
    SetPageActionParams,
};
use codeg_extension::hooks::{HookPayload, PromptBeforeOutput};
use codeg_extension::protocol::{
    CancelParams, CommandInvokeParams, ContribRequestParams, HookOutput, InitializeParams,
    InitializeResult, LocaleChangedParams, Message, PanelRequestParams, SettingsMigrateParams,
    SettingsMigrateResult, ToolCallParams,
};
use codeg_extension::runtime::RunMode;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

fn samples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("schema")
        .join("samples")
}

fn sample(name: &str) -> Value {
    let path = samples_dir().join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{name}: {error}"))
}

/// `value` reads as `T` and `T` writes back the same value.
fn round_trip<T: DeserializeOwned + Serialize>(name: &str, value: &Value) -> T {
    let typed: T = serde_json::from_value(value.clone())
        .unwrap_or_else(|error| panic!("{name}: does not read as the type: {error}"));
    let back = serde_json::to_value(&typed).unwrap_or_else(|error| panic!("{name}: {error}"));
    assert_eq!(&back, value, "{name}: writes back differently");
    typed
}

/// The sample is a JSON-RPC message that writes back unchanged.
fn message(name: &str) -> Message {
    let value = sample(name);
    let message =
        Message::from_value(value.clone()).unwrap_or_else(|error| panic!("{name}: {error}"));
    assert_eq!(
        message.to_value(),
        value,
        "{name}: message writes back differently"
    );
    message
}

/// The params of a request or notification sample, with its method.
fn params(name: &str, method: &str) -> Value {
    let (actual, params) = match message(name) {
        Message::Request(request) => (request.method, request.params),
        Message::Notification(notification) => (notification.method, notification.params),
        Message::Response(_) => panic!("{name} is a response"),
    };
    assert_eq!(actual, method, "{name}");
    params.unwrap_or_else(|| panic!("{name} has no params"))
}

/// The result of a successful response sample.
fn result(name: &str) -> Value {
    match message(name) {
        Message::Response(response) => response
            .outcome
            .unwrap_or_else(|error| panic!("{name} is an error: {error}")),
        _ => panic!("{name} is not a response"),
    }
}

const ALL_SAMPLES: &[&str] = &[
    "contrib-changed.json",
    "contrib-delta-activation.json",
    "contrib-delta-invalidated.json",
    "contrib-delta-keep-pages-alive.json",
    "contrib-delta-nav-badge.json",
    "contrib-delta-panel-post.json",
    "contrib-delta-status-bar.json",
    "contrib-deltas.json",
    "contrib-open-panel.json",
    "contrib-snapshot.json",
    "contrib-notify.json",
    "frame-action.json",
    "frame-bootstrap.json",
    "frame-context.json",
    "frame-file-drag.json",
    "frame-hello.json",
    "frame-host-call-result.json",
    "frame-host-call.json",
    "frame-ready.json",
    "frame-request-result.json",
    "frame-request.json",
    "frame-resize.json",
    "frame-revoked.json",
    "frame-watch-file-drag.json",
    "frame-window-call-result.json",
    "frame-window-call-set-page-action.json",
    "frame-window-call.json",
    "protocol-cancel.json",
    "protocol-command-invoke.json",
    "protocol-contrib-request.json",
    "protocol-error.json",
    "protocol-event-deliver.json",
    "protocol-exit.json",
    "protocol-hook-run-result.json",
    "protocol-hook-run.json",
    "protocol-host-call-result.json",
    "protocol-host-call.json",
    "protocol-initialize-migrate.json",
    "protocol-initialize-result.json",
    "protocol-initialize.json",
    "protocol-initialized.json",
    "protocol-locale-changed.json",
    "protocol-log.json",
    "protocol-nav-badge.json",
    "protocol-panel-post.json",
    "protocol-panel-request.json",
    "protocol-settings-changed.json",
    "protocol-settings-migrate-result.json",
    "protocol-settings-migrate.json",
    "protocol-shutdown.json",
    "protocol-status-bar.json",
    "protocol-tool-call.json",
];

#[test]
fn samples_every_file_is_covered_by_a_test() {
    let on_disk: BTreeSet<String> = std::fs::read_dir(samples_dir())
        .expect("samples dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        // Only this test's samples: other streams keep theirs in the same
        // directory (`manifest-*.json` is K0a-1's).
        .filter(|name| {
            name.ends_with(".json")
                && ["protocol-", "frame-", "contrib-"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
        })
        .collect();
    let listed: BTreeSet<String> = ALL_SAMPLES.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(on_disk, listed);
}

#[test]
fn samples_protocol_handshake() {
    let init: InitializeParams = round_trip(
        "protocol-initialize.json",
        &params("protocol-initialize.json", "initialize"),
    );
    assert_eq!(init.mode, RunMode::Normal);
    assert!(init.set_secret_keys.is_empty());

    let migrate: InitializeParams = round_trip(
        "protocol-initialize-migrate.json",
        &params("protocol-initialize-migrate.json", "initialize"),
    );
    assert_eq!(migrate.mode, RunMode::Migrate);
    assert_eq!(migrate.set_secret_keys, ["token"]);
    let secret_fields: Vec<&str> = migrate
        .secret_setting_keys
        .iter()
        .map(|key| key.as_str())
        .collect();
    assert_eq!(secret_fields, ["token", "webhook"]);
    assert!(!migrate.settings.contains_key("token"));

    let answer: InitializeResult = round_trip(
        "protocol-initialize-result.json",
        &result("protocol-initialize-result.json"),
    );
    assert_eq!(answer.handlers.hooks, [HookEvent::PromptBefore]);

    match message("protocol-initialized.json") {
        Message::Notification(notification) => {
            assert_eq!(notification.method, "initialized");
            assert_eq!(notification.params, None);
        }
        other => panic!("unexpected {other:?}"),
    }
    let _: EmptyParams = round_trip(
        "protocol-shutdown.json",
        &params("protocol-shutdown.json", "shutdown"),
    );
    match message("protocol-exit.json") {
        Message::Notification(notification) => assert_eq!(notification.method, "exit"),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn samples_protocol_host_to_extension() {
    let hook: HookPayload = round_trip(
        "protocol-hook-run.json",
        &params("protocol-hook-run.json", "hook/run"),
    );
    assert_eq!(hook.event(), HookEvent::PromptBefore);
    let hook_result = result("protocol-hook-run-result.json");
    let _: PromptBeforeOutput = round_trip("protocol-hook-run-result.json", &hook_result);
    let decoded = HookOutput::decode(hook.event(), hook_result).expect("hook output");
    assert_eq!(decoded.event(), HookEvent::PromptBefore);

    let event: ExtensionEvent = round_trip(
        "protocol-event-deliver.json",
        &params("protocol-event-deliver.json", "event/deliver"),
    );
    assert_eq!(event.name().as_str(), "turn.completed");

    let _: SettingsValues = round_trip(
        "protocol-settings-changed.json",
        &params("protocol-settings-changed.json", "settings/changed"),
    );
    let locale: LocaleChangedParams = round_trip(
        "protocol-locale-changed.json",
        &params("protocol-locale-changed.json", "locale/changed"),
    );
    assert_eq!(locale.locale, "zh-CN");
    let _: CommandInvokeParams = round_trip(
        "protocol-command-invoke.json",
        &params("protocol-command-invoke.json", "command/invoke"),
    );
    let _: PanelRequestParams = round_trip(
        "protocol-panel-request.json",
        &params("protocol-panel-request.json", "panel/request"),
    );
    let _: ToolCallParams = round_trip(
        "protocol-tool-call.json",
        &params("protocol-tool-call.json", "tool/call"),
    );
    let _: SettingsMigrateParams = round_trip(
        "protocol-settings-migrate.json",
        &params("protocol-settings-migrate.json", "settings/migrate"),
    );
    let _: SettingsMigrateResult = round_trip(
        "protocol-settings-migrate-result.json",
        &result("protocol-settings-migrate-result.json"),
    );
    let _: ContribRequestParams = round_trip(
        "protocol-contrib-request.json",
        &params("protocol-contrib-request.json", "contrib/request"),
    );
    let _: CancelParams = round_trip(
        "protocol-cancel.json",
        &params("protocol-cancel.json", "$/cancelRequest"),
    );
}

#[test]
fn samples_protocol_extension_to_host() {
    let host_call = params("protocol-host-call.json", "conversations/sendPrompt");
    let _: SendPromptParams = round_trip("protocol-host-call.json", &host_call);
    let call = HostCall::parse("conversations/sendPrompt", Some(host_call)).expect("host call");
    assert_eq!(call.method(), Method::ConversationsSendPrompt);
    let _: SendPromptResult = round_trip(
        "protocol-host-call-result.json",
        &result("protocol-host-call-result.json"),
    );

    match message("protocol-error.json") {
        Message::Response(response) => {
            let error = response.outcome.expect_err("an error response");
            assert_eq!(error.code, ExtErrorCode::InvalidState);
        }
        other => panic!("unexpected {other:?}"),
    }

    let _: LogParams = round_trip("protocol-log.json", &params("protocol-log.json", "log"));
    let post: PanelPost = round_trip(
        "protocol-panel-post.json",
        &params("protocol-panel-post.json", "ui/panelPost"),
    );
    let spec = post.spec.clone().expect("spec");
    let mut state = spec.state.clone().unwrap_or_default();
    post.state.expect("patch").apply(&mut state).expect("apply");
    assert_eq!(state.get("status"), Some(&Value::from("In Progress")));

    let _: StatusBarItemUpdate = round_trip(
        "protocol-status-bar.json",
        &params("protocol-status-bar.json", "ui/statusBar"),
    );
    let _: NavBadgeUpdate = round_trip(
        "protocol-nav-badge.json",
        &params("protocol-nav-badge.json", "ui/navBadge"),
    );
}

#[test]
fn samples_frame_bridge() {
    let _: FrameBootstrap = round_trip("frame-bootstrap.json", &sample("frame-bootstrap.json"));
    let _: FrameWindowMessage = round_trip("frame-hello.json", &sample("frame-hello.json"));
    let ready: FrameReadyParams = round_trip(
        "frame-ready.json",
        &params("frame-ready.json", "frame/ready"),
    );
    assert_eq!(ready.api, codeg_extension::api::ApiVersion::CURRENT);
    for method in &ready.methods {
        // The window methods are answered by the window, not the gateway.
        if window_method(method).is_some() {
            continue;
        }
        let spec = codeg_extension::api::method_spec(method).expect("a host method");
        assert!(spec.allows_surface(CallSurface::Frame), "{method}");
    }
    assert!(ready.methods.iter().any(|method| method == "ui/openUrl"));
    assert!(ready
        .methods
        .iter()
        .any(|method| method == "ui/setPageAction"));
    assert_eq!(ready.context.theme.zoom, Some(110));
    let font = ready.context.theme.font.as_ref().expect("a font");
    assert_eq!(font.family, "Inter Variable");
    assert!(font.data.starts_with("data:font/woff2;base64,"));
    let context: FrameContext = round_trip(
        "frame-context.json",
        &params("frame-context.json", "frame/context"),
    );
    assert!(context.launch.is_some());
    let open: OpenUrlParams = round_trip(
        "frame-window-call.json",
        &params("frame-window-call.json", "ui/openUrl"),
    );
    assert!(open.url.starts_with("https://"));
    assert!(codeg_extension::api::method_spec("ui/openUrl").is_none());
    let opened: OpenUrlResult = round_trip(
        "frame-window-call-result.json",
        &result("frame-window-call-result.json"),
    );
    assert!(opened.opened);
    // API 1.3: page header actions.
    let set: SetPageActionParams = round_trip(
        "frame-window-call-set-page-action.json",
        &params("frame-window-call-set-page-action.json", "ui/setPageAction"),
    );
    assert_eq!(set.badge, Some(Some(3)));
    assert_eq!(set.disabled, None);
    assert_eq!(set.busy, Some(true));
    assert_eq!(
        window_method("ui/setPageAction").map(|spec| spec.since),
        Some(3)
    );
    let action: FrameActionParams = round_trip(
        "frame-action.json",
        &params("frame-action.json", "frame/action"),
    );
    assert_eq!(action.id, "refresh");
    // API 1.8: files dragged over the frame.
    let watch: FrameWatchFileDragParams = round_trip(
        "frame-watch-file-drag.json",
        &params("frame-watch-file-drag.json", "frame/watchFileDrag"),
    );
    assert!(watch.watch);
    let drag: FrameFileDragParams = round_trip(
        "frame-file-drag.json",
        &params("frame-file-drag.json", "frame/fileDrag"),
    );
    assert!(matches!(drag, FrameFileDragParams::Drop { ref paths, .. } if paths.len() == 1));
    let _: FrameRequestParams = round_trip(
        "frame-request.json",
        &params("frame-request.json", "frame/request"),
    );
    assert!(result("frame-request-result.json").is_object());

    let create = params("frame-host-call.json", "conversations/create");
    let call = HostCall::parse("conversations/create", Some(create)).expect("host call");
    call.spec()
        .authorize(CallSurface::Frame, false, |_| true)
        .expect("frames may create conversations");
    let _: CreateConversationResult = round_trip(
        "frame-host-call-result.json",
        &result("frame-host-call-result.json"),
    );
    let _: FrameResizeParams = round_trip(
        "frame-resize.json",
        &params("frame-resize.json", "frame/resize"),
    );
    let _: FrameRevokedParams = round_trip(
        "frame-revoked.json",
        &params("frame-revoked.json", "frame/revoked"),
    );
}

#[test]
fn samples_frontend_contract() {
    let _: ContributionsChanged =
        round_trip("contrib-changed.json", &sample("contrib-changed.json"));
    for name in [
        "contrib-delta-panel-post.json",
        "contrib-delta-status-bar.json",
        "contrib-delta-nav-badge.json",
        "contrib-delta-keep-pages-alive.json",
        "contrib-delta-activation.json",
        "contrib-delta-invalidated.json",
    ] {
        let delta: ContributionDelta = round_trip(name, &sample(name));
        let is_activation = matches!(delta.change, DeltaChange::Activation { .. });
        assert_eq!(
            delta.change.source_activation().is_none(),
            is_activation,
            "{name}"
        );
    }
    let deltas: ContributionDeltas =
        round_trip("contrib-deltas.json", &sample("contrib-deltas.json"));
    assert!(deltas.complete);
    let _: OpenPanelRequest = round_trip(
        "contrib-open-panel.json",
        &sample("contrib-open-panel.json"),
    );
    let _: ExtensionNotification =
        round_trip("contrib-notify.json", &sample("contrib-notify.json"));

    let snapshot: ContributionSnapshot =
        round_trip("contrib-snapshot.json", &sample("contrib-snapshot.json"));
    let extension = &snapshot.extensions[0];
    assert_eq!(snapshot.activations[0].activation, extension.activation);
    for panel in &extension.panels {
        assert_eq!(panel.key.instance, extension.instance);
        assert_eq!(panel.key.panel, panel.panel.id.as_str());
    }
    if let Some(icon) = &extension.icon {
        if let Some(file) = icon.file() {
            assert!(extension.media.contains_key(file), "media lacks {file}");
        }
    }
}
