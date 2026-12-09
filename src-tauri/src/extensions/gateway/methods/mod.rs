//! The method table's routing: every `HostCall` variant to its handler.
//!
//! Owner: integrator (real implementation). The match is exhaustive over
//! `codeg_extension::api::HostCall`, so a method added to the table without a
//! handler does not compile, and a handler cannot be reached under another
//! method's name.
//!
//! Which file has which methods (OUTLINE §5): `conversations` (M1, with
//! `permissions/respond`); `folders`, `tasks`, `automations` (M2); `notify`
//! (with `log`), `ui`, `storage`, `settings`, `secrets`, `agents`, `usage`
//! (M3); `timeline` (B2, phase two).

pub mod agents;
pub mod automations;
pub mod conversations;
pub mod folders;
pub mod notify;
pub mod secrets;
pub mod settings;
pub mod storage;
pub mod tasks;
pub mod timeline;
pub mod ui;
pub mod usage;

use codeg_extension::api::{HostCall, MethodKind, MethodSpec};
use codeg_extension::{ExtError, ExtResult};
use serde::Serialize;
use serde_json::Value;

use super::MethodContext;

/// Serves a request: the handler's result as the JSON-RPC result.
///
/// Errors: the handler's; `invalid_request` when `call` is a notification.
pub async fn dispatch_request(cx: &MethodContext<'_>, call: HostCall) -> ExtResult<Value> {
    match call {
        HostCall::ConversationsList(params) => to_value(conversations::list(cx, params).await),
        HostCall::ConversationsGet(params) => to_value(conversations::get(cx, params).await),
        HostCall::ConversationsMessages(params) => {
            to_value(conversations::messages(cx, params).await)
        }
        HostCall::ConversationsCreate(params) => to_value(conversations::create(cx, params).await),
        HostCall::ConversationsSendPrompt(params) => {
            to_value(conversations::send_prompt(cx, params).await)
        }
        HostCall::ConversationsCancel(params) => to_value(conversations::cancel(cx, params).await),
        HostCall::PermissionsRespond(params) => {
            to_value(conversations::respond_permission(cx, params).await)
        }
        HostCall::FoldersList(params) => to_value(folders::list(cx, params).await),
        HostCall::FoldersGet(params) => to_value(folders::get(cx, params).await),
        HostCall::GitStatus(params) => to_value(folders::git_status(cx, params).await),
        HostCall::GitHead(params) => to_value(folders::git_head(cx, params).await),
        HostCall::TasksList(params) => to_value(tasks::list(cx, params).await),
        HostCall::TasksGet(params) => to_value(tasks::get(cx, params).await),
        HostCall::TasksCreate(params) => to_value(tasks::create(cx, params).await),
        HostCall::TasksStart(params) => to_value(tasks::start(cx, params).await),
        HostCall::TasksCancel(params) => to_value(tasks::cancel(cx, params).await),
        HostCall::TasksAddNote(params) => to_value(tasks::add_note(cx, params).await),
        HostCall::AutomationsList(params) => to_value(automations::list(cx, params).await),
        HostCall::AutomationsCreate(params) => to_value(automations::create(cx, params).await),
        HostCall::AutomationsRunNow(params) => to_value(automations::run_now(cx, params).await),
        HostCall::NotifySystem(params) => to_value(notify::system(cx, params).await),
        HostCall::NotifyToast(params) => to_value(notify::toast(cx, params).await),
        HostCall::NotifyChannel(params) => to_value(notify::channel(cx, params).await),
        HostCall::UiOpenPanel(params) => to_value(ui::open_panel(cx, params).await),
        HostCall::StorageGet(params) => to_value(storage::get(cx, params).await),
        HostCall::StorageSet(params) => to_value(storage::set(cx, params).await),
        HostCall::StorageDelete(params) => to_value(storage::delete(cx, params).await),
        HostCall::StorageKeys(params) => to_value(storage::keys(cx, params).await),
        HostCall::SettingsGet(params) => to_value(settings::get(cx, params).await),
        HostCall::SecretsGet(params) => to_value(secrets::get(cx, params).await),
        HostCall::SecretsSet(params) => to_value(secrets::set(cx, params).await),
        HostCall::SecretsDelete(params) => to_value(secrets::delete(cx, params).await),
        HostCall::AgentsList(params) => to_value(agents::list(cx, params).await),
        HostCall::UsageSummary(params) => to_value(usage::summary(cx, params).await),
        HostCall::ConversationsAppendTimelineItem(params) => {
            to_value(timeline::append(cx, params).await)
        }
        HostCall::ConversationsRemoveTimelineItem(params) => {
            to_value(timeline::remove(cx, params).await)
        }
        call @ (HostCall::UiPanelPost(_)
        | HostCall::UiStatusBar(_)
        | HostCall::UiNavBadge(_)
        | HostCall::Log(_)) => Err(not_this_kind(call.spec())),
    }
}

/// Handles a notification.
///
/// Errors (logged by the gateway, never answered): the handler's;
/// `invalid_request` when `call` is a request.
pub fn dispatch_notification(cx: &MethodContext<'_>, call: HostCall) -> ExtResult<()> {
    match call {
        HostCall::UiPanelPost(params) => ui::panel_post(cx, params),
        HostCall::UiStatusBar(params) => ui::status_bar(cx, params),
        HostCall::UiNavBadge(params) => ui::nav_badge(cx, params),
        HostCall::Log(params) => notify::log(cx, params),
        other => Err(not_this_kind(other.spec())),
    }
}

/// The error for a request sent as a notification, or the other way round.
fn not_this_kind(spec: &MethodSpec) -> ExtError {
    match spec.kind {
        MethodKind::Notification => ExtError::invalid_request(format!(
            "`{}` is a notification: send it without an id",
            spec.name
        )),
        MethodKind::Request => {
            ExtError::invalid_request(format!("`{}` is a request: send it with an id", spec.name))
        }
    }
}

/// A handler's typed result as the JSON-RPC result.
fn to_value<T: Serialize>(result: ExtResult<T>) -> ExtResult<Value> {
    result.and_then(|value| {
        serde_json::to_value(value)
            .map_err(|error| ExtError::internal(format!("serializing the result failed: {error}")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_extension::api::Method;

    #[test]
    fn methods_wrong_kind_errors_name_the_method() {
        let error = not_this_kind(Method::Log.spec());
        assert!(error.is(codeg_extension::ExtErrorCode::InvalidRequest));
        assert!(error.message.contains("`log`"));
        let error = not_this_kind(Method::StorageGet.spec());
        assert!(error.message.contains("with an id"));
    }

    #[test]
    fn methods_to_value_serializes_results() {
        let value = to_value(Ok(codeg_extension::api::EmptyResult {})).expect("serializes");
        assert_eq!(value, serde_json::json!({}));
    }
}
