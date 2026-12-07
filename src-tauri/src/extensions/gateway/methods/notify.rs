//! Notifications (plan §6.2 `notify`, deltas D61) and the `log` notification.
//!
//! Owner after wave 0: M3. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.

use codeg_extension::api::logging::LogParams;
use codeg_extension::api::notify::{ChannelMessageParams, SystemNotificationParams, ToastParams};
use codeg_extension::api::EmptyResult;
use codeg_extension::{ExtError, ExtResult};

use crate::extensions::gateway::MethodContext;

/// `notify/system`. A system notification: on the desktop backend shown directly; on a server backend sent as `extensions://notify` with `kind: system` (plan deltas D61).
pub async fn system(
    cx: &MethodContext<'_>,
    params: SystemNotificationParams,
) -> ExtResult<EmptyResult> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

/// `notify/toast`. A toast: `extensions://notify` with `kind: toast` (plan deltas D61).
pub async fn toast(cx: &MethodContext<'_>, params: ToastParams) -> ExtResult<EmptyResult> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

/// `notify/channel`. A message to a configured IM channel (`ChatChannelManager`); `invalid_state` when none is configured.
pub async fn channel(
    cx: &MethodContext<'_>,
    params: ChannelMessageParams,
) -> ExtResult<EmptyResult> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

/// `log`: appends to the caller's log ring and Codeg's log (target `codeg_lib::extensions::ext`, field `ext_id`). Allowed in every mode.
pub fn log(cx: &MethodContext<'_>, params: LogParams) -> ExtResult<()> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "M3: pending"]
    async fn methods_notify_toast_emits_notify_event_kind_toast() {
        // toast emits extensions://notify with kind toast, the instance and the message.
    }

    #[tokio::test]
    #[ignore = "M3: pending"]
    async fn methods_notify_system_on_server_emits_kind_system() {
        // On a WebOnly emitter notify/system emits extensions://notify with kind system.
    }

    #[tokio::test]
    #[ignore = "M3: pending"]
    async fn methods_notify_channel_without_channel_is_invalid_state() {
        // No IM channel configured: invalid_state.
    }

    #[tokio::test]
    #[ignore = "M3: pending"]
    async fn methods_log_appends_to_the_instance_ring() {
        // log appends one line (source log, the given level) to the caller's ring only.
    }
}
