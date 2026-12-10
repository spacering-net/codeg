//! Notifications (plan §6.2 `notify`, deltas D61) and the `log` notification.
//!
//! Owner after wave 0: M3. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.
//!
//! - `notify/toast` always reaches the clients as [`NOTIFY_EVENT`] with
//!   `kind: toast`.
//! - `notify/system` is posted by the desktop backend itself (under Codeg's
//!   notification switch); a server backend has no desktop and sends the same
//!   event with `kind: system`, and its clients decide how to show it.
//! - `notify/channel` sends to the user's connected IM channels and counts as
//!   delivered when at least one channel took it.
//! - `log` writes one line to the caller's log ring and Codeg's log (the
//!   [`LogSink`](crate::extensions::runtime::process::LogSink) does both).
//!
//! The three notifications share one rate limit per instance
//! ([`NOTIFY_BURST`](crate::extensions::gateway::NOTIFY_BURST)); past it a
//! call is `rate_limited`.

use std::time::{Duration, Instant};

use codeg_extension::api::conversations::truncate_utf8;
use codeg_extension::api::logging::{LogParams, MAX_LOG_MESSAGE_BYTES};
use codeg_extension::api::notify::{
    ChannelMessageParams, NotifyTarget, SystemNotificationParams, ToastParams, ToastTone,
    MAX_BODY_CHARS, MAX_TITLE_CHARS,
};
use codeg_extension::api::EmptyResult;
use codeg_extension::cli_wire::LogSource;
use codeg_extension::contrib::{ExtensionNotification, NotificationKind, NOTIFY_EVENT};
use codeg_extension::{ExtError, ExtResult};

use crate::chat_channel::error::ChatChannelError;
use crate::chat_channel::types::RichMessage;
use crate::extensions::gateway::MethodContext;
use crate::web::event_bridge::emit_event;

/// How long one IM channel may take to accept a message. Sends are real
/// remote calls (Telegram, Feishu, WeChat) and can stall; the call's own
/// cancellation still ends the wait earlier.
const CHANNEL_SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// The status `ChatChannelManager::get_status` reports for a channel that is
/// up.
const CHANNEL_CONNECTED: &str = "connected";

/// `notify/system`. A system notification: on the desktop backend shown directly; on a server backend sent as `extensions://notify` with `kind: system` (plan deltas D61).
///
/// The title and body are cut to [`MAX_TITLE_CHARS`] and [`MAX_BODY_CHARS`]
/// characters. On the desktop the user's notification switch (the one the
/// personal agent's notifications obey) applies: off means nothing is
/// posted, "hide contents" posts the title only. Errors: `invalid_params`
/// for an `open` target that names an undeclared panel or a non-web URL;
/// `unavailable` when the desktop could not post it.
pub async fn system(
    cx: &MethodContext<'_>,
    params: SystemNotificationParams,
) -> ExtResult<EmptyResult> {
    check_target(cx, params.open.as_ref())?;
    cx.limits.take_notification(cx.instance(), Instant::now())?;
    let title = cut_chars(&params.title, MAX_TITLE_CHARS);
    let body = cut_chars(&params.body, MAX_BODY_CHARS);

    #[cfg(feature = "tauri-runtime")]
    if let crate::web::event_bridge::EventEmitter::Tauri(app) = &cx.deps.services.emitter {
        let gate = crate::personal_agent::reach::gate(&cx.deps.services.db.conn).await;
        if !gate.enabled {
            return Ok(EmptyResult {});
        }
        let body = if gate.hide_body { String::new() } else { body };
        crate::commands::notification::post_system_notification(app, title, body, None)
            .await
            .map_err(|detail| {
                ExtError::unavailable(format!("the system notification was not posted: {detail}"))
            })?;
        return Ok(EmptyResult {});
    }

    emit_event(
        &cx.deps.services.emitter,
        NOTIFY_EVENT,
        ExtensionNotification {
            instance: cx.instance().clone(),
            kind: NotificationKind::System,
            message: body,
            title: Some(title),
            tone: ToastTone::Info,
            open: params.open,
        },
    );
    Ok(EmptyResult {})
}

/// `notify/toast`. A toast: `extensions://notify` with `kind: toast` (plan deltas D61).
///
/// The message and title are cut to their limits; the tone defaults to
/// `info`. Errors: `invalid_params` for an `open` target that names an
/// undeclared panel or a non-web URL.
pub async fn toast(cx: &MethodContext<'_>, params: ToastParams) -> ExtResult<EmptyResult> {
    check_target(cx, params.open.as_ref())?;
    cx.limits.take_notification(cx.instance(), Instant::now())?;
    emit_event(
        &cx.deps.services.emitter,
        NOTIFY_EVENT,
        ExtensionNotification {
            instance: cx.instance().clone(),
            kind: NotificationKind::Toast,
            message: cut_chars(&params.message, MAX_BODY_CHARS),
            title: params
                .title
                .as_deref()
                .map(|title| cut_chars(title, MAX_TITLE_CHARS)),
            tone: params.tone.unwrap_or_default(),
            open: params.open,
        },
    );
    Ok(EmptyResult {})
}

/// `notify/channel`. A message to a configured IM channel (`ChatChannelManager`); `unavailable` when none is configured (the contract, `api/notify.rs`).
///
/// With `channelId`: that channel (the `chat_channel` row id), which must be
/// connected now (`not_found` otherwise; `invalid_params` when the id is not
/// a number). Without: every connected channel, delivered when at least one
/// took it. The message carries the extension's id as its title. Errors:
/// `unavailable` when no channel is connected or every send failed;
/// `timeout` when the named channel did not answer in time.
pub async fn channel(
    cx: &MethodContext<'_>,
    params: ChannelMessageParams,
) -> ExtResult<EmptyResult> {
    cx.limits.take_notification(cx.instance(), Instant::now())?;
    let channels = &cx.deps.services.chat_channels;
    let message = RichMessage::info(cut_chars(&params.text, MAX_BODY_CHARS))
        .with_title(cx.instance().to_string());

    if let Some(channel_id) = params.channel_id.as_deref() {
        let id: i32 = channel_id.trim().parse().map_err(|_| {
            ExtError::invalid_params(format!("channelId {channel_id:?} is not a channel id"))
        })?;
        if channels.get_status().await.is_empty() {
            return Err(no_channel());
        }
        return match tokio::time::timeout(
            CHANNEL_SEND_TIMEOUT,
            channels.send_to_channel(id, &message),
        )
        .await
        {
            Ok(Ok(_)) => Ok(EmptyResult {}),
            Ok(Err(ChatChannelError::NotFound(_))) => Err(ExtError::not_found(format!(
                "IM channel {id} is not configured or not connected"
            ))),
            Ok(Err(error)) => Err(ExtError::unavailable(format!(
                "IM channel {id} did not take the message: {error}"
            ))),
            Err(_) => Err(ExtError::timeout(format!(
                "IM channel {id} did not answer within {} s",
                CHANNEL_SEND_TIMEOUT.as_secs()
            ))),
        };
    }

    let connected: Vec<i32> = channels
        .get_status()
        .await
        .into_iter()
        .filter(|status| status.status == CHANNEL_CONNECTED)
        .map(|status| status.channel_id)
        .collect();
    if connected.is_empty() {
        return Err(no_channel());
    }
    let mut failures: Vec<String> = Vec::new();
    let mut delivered = false;
    for id in connected {
        match tokio::time::timeout(CHANNEL_SEND_TIMEOUT, channels.send_to_channel(id, &message))
            .await
        {
            Ok(Ok(_)) => delivered = true,
            Ok(Err(error)) => failures.push(format!("{id}: {error}")),
            Err(_) => failures.push(format!("{id}: no answer")),
        }
    }
    if delivered {
        Ok(EmptyResult {})
    } else {
        Err(ExtError::unavailable(format!(
            "no IM channel took the message ({})",
            failures.join("; ")
        )))
    }
}

/// `log`: appends to the caller's log ring and Codeg's log (target `codeg_lib::extensions::ext`, field `ext_id`). Allowed in every mode.
///
/// One line per call: the message cut to [`MAX_LOG_MESSAGE_BYTES`], then the
/// `data` as JSON (cut the same way) after a space. Synchronous; the sink
/// writes Codeg's log itself, so nothing is traced here.
pub fn log(cx: &MethodContext<'_>, params: LogParams) -> ExtResult<()> {
    let (message, _) = truncate_utf8(&params.message, MAX_LOG_MESSAGE_BYTES);
    let mut line = message.to_owned();
    if let Some(data) = params.data.as_ref() {
        let json = serde_json::to_string(data)
            .map_err(|error| ExtError::invalid_params(format!("log data: {error}")))?;
        let (json, _) = truncate_utf8(&json, MAX_LOG_MESSAGE_BYTES);
        line.push(' ');
        line.push_str(json);
    }
    cx.deps
        .logs
        .append(cx.instance(), params.level, LogSource::Log, &line);
    Ok(())
}

/// `text` cut to at most `max` characters.
fn cut_chars(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => text[..end].to_owned(),
        None => text.to_owned(),
    }
}

/// The refusal when no IM channel is set up.
fn no_channel() -> ExtError {
    ExtError::unavailable("no IM channel is configured and connected")
}

/// Checks what a notification opens: one of the caller's own panels, or a
/// web page.
fn check_target(cx: &MethodContext<'_>, target: Option<&NotifyTarget>) -> ExtResult<()> {
    match target {
        Some(NotifyTarget::Panel { panel }) => {
            let declared = cx
                .active
                .manifest
                .contributes
                .panels
                .iter()
                .any(|declared| declared.id.as_str() == panel);
            if declared {
                Ok(())
            } else {
                Err(ExtError::invalid_params(format!(
                    "open: the manifest declares no panel {panel:?}"
                )))
            }
        }
        Some(NotifyTarget::Url { url }) => {
            let lower = url.trim_start().to_ascii_lowercase();
            if lower.starts_with("https://") || lower.starts_with("http://") {
                Ok(())
            } else {
                Err(ExtError::invalid_params(
                    "open: only http and https URLs can be opened",
                ))
            }
        }
        Some(NotifyTarget::Conversation { .. } | NotifyTarget::Task { .. }) | None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use codeg_extension::api::logging::{LogLevel, LogParams};
    use codeg_extension::api::notify::{
        ChannelMessageParams, NotifyTarget, SystemNotificationParams, ToastParams, ToastTone,
        MAX_TITLE_CHARS,
    };
    use codeg_extension::cli_wire::LogSource;
    use codeg_extension::contrib::{ExtensionNotification, NotificationKind, NOTIFY_EVENT};
    use codeg_extension::testing::instance;
    use codeg_extension::ExtErrorCode;
    use serde_json::json;

    use crate::extensions::gateway::testkit::fixture;
    use crate::web::event_bridge::WebEvent;

    fn notifications(
        rx: &mut tokio::sync::broadcast::Receiver<WebEvent>,
    ) -> Vec<ExtensionNotification> {
        let mut found = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if event.channel == NOTIFY_EVENT {
                found.push(
                    serde_json::from_value((*event.payload).clone()).expect("a notification"),
                );
            }
        }
        found
    }

    #[tokio::test]
    async fn methods_notify_toast_emits_notify_event_kind_toast() {
        // toast emits extensions://notify with kind toast, the instance and the message.
        let fx = fixture().await;
        let activation = fx.activate("acme.board", &[]);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let mut rx = fx.state.event_broadcaster.subscribe();

        super::toast(
            &cx,
            ToastParams {
                message: "3 new errors".to_owned(),
                title: Some("t".repeat(MAX_TITLE_CHARS + 10)),
                tone: None,
                open: Some(NotifyTarget::Conversation {
                    conversation_id: "8".to_owned(),
                }),
            },
        )
        .await
        .expect("toast");

        let sent = notifications(&mut rx);
        assert_eq!(sent.len(), 1, "exactly one notification");
        let toast = &sent[0];
        assert_eq!(toast.instance, instance("acme.board"));
        assert_eq!(toast.kind, NotificationKind::Toast);
        assert_eq!(toast.message, "3 new errors");
        assert_eq!(toast.tone, ToastTone::Info, "the tone defaults to info");
        assert_eq!(
            toast.title.as_deref().map(|title| title.chars().count()),
            Some(MAX_TITLE_CHARS),
            "the title is cut to its limit"
        );
        assert_eq!(
            toast.open,
            Some(NotifyTarget::Conversation {
                conversation_id: "8".to_owned()
            })
        );

        // A web target must be http(s); a panel target must be declared.
        let bad_url = super::toast(
            &cx,
            ToastParams {
                message: "x".to_owned(),
                title: None,
                tone: Some(ToastTone::Error),
                open: Some(NotifyTarget::Url {
                    url: "file:///etc/passwd".to_owned(),
                }),
            },
        )
        .await
        .expect_err("a file URL");
        assert!(bad_url.is(ExtErrorCode::InvalidParams));
        let bad_panel = super::toast(
            &cx,
            ToastParams {
                message: "x".to_owned(),
                title: None,
                tone: None,
                open: Some(NotifyTarget::Panel {
                    panel: "nope".to_owned(),
                }),
            },
        )
        .await
        .expect_err("an undeclared panel");
        assert!(bad_panel.is(ExtErrorCode::InvalidParams));
        assert!(
            notifications(&mut rx).is_empty(),
            "refused toasts send nothing"
        );
    }

    #[tokio::test]
    async fn methods_notify_is_rate_limited_per_instance() {
        // Past the burst a notification is rate_limited and sends nothing;
        // toasts and system notifications share the limit.
        let fx = fixture().await;
        let activation = fx.activate("acme.board", &[]);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let mut rx = fx.state.event_broadcaster.subscribe();
        let toast = || ToastParams {
            message: "tick".to_owned(),
            title: None,
            tone: None,
            open: None,
        };

        let burst = crate::extensions::gateway::NOTIFY_BURST as usize;
        for _ in 0..burst - 1 {
            super::toast(&cx, toast()).await.expect("within the burst");
        }
        super::system(
            &cx,
            SystemNotificationParams {
                title: "t".to_owned(),
                body: "b".to_owned(),
                open: None,
            },
        )
        .await
        .expect("the last of the burst");
        assert_eq!(notifications(&mut rx).len(), burst);

        // Refills at one per second: a few quick calls past the burst find
        // it empty (the test does not take seconds).
        let refused = super::toast(&cx, toast())
            .await
            .expect_err("past the burst");
        assert!(refused.is(ExtErrorCode::RateLimited), "{refused:?}");
        let channel = super::channel(
            &cx,
            ChannelMessageParams {
                text: "x".to_owned(),
                channel_id: None,
            },
        )
        .await
        .expect_err("past the burst");
        assert!(channel.is(ExtErrorCode::RateLimited), "{channel:?}");
        assert!(notifications(&mut rx).is_empty());

        // Another instance has its own limit.
        let other = fx.activate("acme.other", &[]);
        let other_call = fx.call(&other);
        let other_cx = fx.method_cx(&other_call);
        super::toast(&other_cx, toast())
            .await
            .expect("its own limit");
    }

    #[tokio::test]
    async fn methods_notify_system_on_server_emits_kind_system() {
        // On a WebOnly emitter notify/system emits extensions://notify with kind system.
        let fx = fixture().await;
        let activation = fx.activate("acme.board", &[]);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let mut rx = fx.state.event_broadcaster.subscribe();

        super::system(
            &cx,
            SystemNotificationParams {
                title: "Build failed".to_owned(),
                body: "main is red".to_owned(),
                open: None,
            },
        )
        .await
        .expect("system");

        let sent = notifications(&mut rx);
        assert_eq!(
            sent,
            vec![ExtensionNotification {
                instance: instance("acme.board"),
                kind: NotificationKind::System,
                message: "main is red".to_owned(),
                title: Some("Build failed".to_owned()),
                tone: ToastTone::Info,
                open: None,
            }]
        );
    }

    // The name keeps the skeleton's; the contract (`api/notify.rs`) answers
    // `unavailable` when no channel is configured, and that is asserted.
    #[tokio::test]
    async fn methods_notify_channel_without_channel_is_invalid_state() {
        // No IM channel configured: unavailable (the contract's code).
        let fx = fixture().await;
        let activation = fx.activate("acme.board", &[]);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);

        let to_all = super::channel(
            &cx,
            ChannelMessageParams {
                text: "deployed".to_owned(),
                channel_id: None,
            },
        )
        .await
        .expect_err("no channel");
        assert!(to_all.is(ExtErrorCode::Unavailable), "{to_all:?}");

        let to_one = super::channel(
            &cx,
            ChannelMessageParams {
                text: "deployed".to_owned(),
                channel_id: Some("3".to_owned()),
            },
        )
        .await
        .expect_err("no channel");
        assert!(to_one.is(ExtErrorCode::Unavailable), "{to_one:?}");

        let not_an_id = super::channel(
            &cx,
            ChannelMessageParams {
                text: "deployed".to_owned(),
                channel_id: Some("telegram".to_owned()),
            },
        )
        .await
        .expect_err("not an id");
        assert!(not_an_id.is(ExtErrorCode::InvalidParams), "{not_an_id:?}");
    }

    #[tokio::test]
    async fn methods_log_appends_to_the_instance_ring() {
        // log appends one line (source log, the given level) to the caller's ring only.
        let fx = fixture().await;
        let board = fx.activate("acme.board", &[]);
        let _other = fx.activate("acme.other", &[]);
        let call = fx.call(&board);
        let cx = fx.method_cx(&call);
        let before = fx.logs.lines().len();

        super::log(
            &cx,
            LogParams {
                level: LogLevel::Warn,
                message: "rate limited".to_owned(),
                data: Some(json!({ "retryAfter": 30 })),
            },
        )
        .expect("log");
        super::log(
            &cx,
            LogParams {
                level: LogLevel::Debug,
                message: "é".repeat(20_000),
                data: None,
            },
        )
        .expect("log");

        let lines = fx.logs.lines();
        let added = &lines[before..];
        assert_eq!(added.len(), 2, "one line per call");
        let (who, level, source, message) = &added[0];
        assert_eq!(who, &instance("acme.board"));
        assert_eq!(*level, LogLevel::Warn);
        assert_eq!(*source, LogSource::Log);
        assert_eq!(message, r#"rate limited {"retryAfter":30}"#);

        let (who, level, source, message) = &added[1];
        assert_eq!(who, &instance("acme.board"));
        assert_eq!(*level, LogLevel::Debug);
        assert_eq!(*source, LogSource::Log);
        assert!(message.len() <= codeg_extension::api::logging::MAX_LOG_MESSAGE_BYTES);
        assert!(
            message.chars().all(|c| c == 'é'),
            "cut at a character boundary"
        );

        assert!(
            lines
                .iter()
                .all(|(who, _, _, _)| who != &instance("acme.other")),
            "nothing reaches another instance's ring"
        );
    }
}
