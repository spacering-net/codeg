//! Signing a source in (start, hand over a pasted code, say that it is done,
//! cancel, how it stands) and out. Each command is a `_core` fn over the [`SignInService`],
//! shared by its Tauri command (the desktop webview: a local client) and its
//! web handler (`web::handlers::agent_auth`, which tells local from remote by
//! the request); the frontend calls them through `src/lib/api/agent-auth.ts`
//! and follows the `agent-sign-in-flow` event.

use std::collections::BTreeMap;
use std::path::Path;

use codeg_protocol::agent::{AgentInstanceId, ResolvedLaunch, SignInFlow, SignInInteraction};

use crate::acp::manager::ConnectionManager;
use crate::agent_auth::service::launch_to_sign_out;
use crate::agent_auth::{ClientOrigin, SignInError, SignInService};
use crate::agents::catalog;
use crate::app_error::AppCommandError;
use crate::commands::sources::{check_sign_out, given_up, placing};
use crate::db::AppDatabase;
use crate::sources::announce;
use crate::web::event_bridge::EventEmitter;

pub(super) fn command_error(err: SignInError) -> AppCommandError {
    match err {
        SignInError::Resolve(message) => AppCommandError::configuration_invalid(message),
        SignInError::NotRunning(_) => AppCommandError::not_found(err.to_string())
            .with_i18n("AgentAuth.errors.notRunning", BTreeMap::new()),
        SignInError::NoCode(_) => AppCommandError::invalid_input(err.to_string()),
        SignInError::Code(ref reason) => {
            let params = BTreeMap::from([("reason".to_owned(), reason.clone())]);
            AppCommandError::authentication_failed(err.to_string())
                .with_i18n("AgentAuth.errors.codeRefused", params)
        }
        SignInError::CodeInFlight(_) => AppCommandError::invalid_input(err.to_string()),
        SignInError::SignOut(message) => AppCommandError::task_execution_failed(message),
    }
}

/// Start signing `instance` in, or the flow already running for it.
/// `interaction`: `terminal` asks for the terminal sign-in and `device_code`
/// for one that needs no browser here; anything else leaves the method to the
/// agent (never `browser` for a remote `origin`).
#[codeg_macros::boxed_async]
pub async fn agent_auth_start_core(
    service: &SignInService,
    instance: AgentInstanceId,
    interaction: Option<SignInInteraction>,
    origin: ClientOrigin,
) -> Result<SignInFlow, AppCommandError> {
    // Not while a login is being dropped that this one would sign in to.
    let _placing = placing().await;
    service
        .start(instance, interaction, origin)
        .await
        .map_err(command_error)
}

/// Hand the code the user pasted to the running sign-in. `flow`: the one the
/// page shows (`SignInFlow::id`), here and below; without it, whichever runs.
#[codeg_macros::boxed_async]
pub async fn agent_auth_submit_code_core(
    service: &SignInService,
    instance: AgentInstanceId,
    flow: Option<u64>,
    code: String,
) -> Result<SignInFlow, AppCommandError> {
    service
        .submit_code(&instance, flow, &code)
        .await
        .map_err(command_error)
}

/// Cancel the running sign-in, or let go of one that failed: a login that was
/// being added goes with it. Nothing when another one than `flow` runs.
#[codeg_macros::boxed_async]
pub async fn agent_auth_cancel_core(
    service: &SignInService,
    db: &AppDatabase,
    data_dir: &Path,
    emitter: &EventEmitter,
    instance: AgentInstanceId,
    flow: Option<u64>,
) -> Result<(), AppCommandError> {
    let last = service.flow(&instance).map(|last| last.id);
    if flow.is_some_and(|flow| last.is_some_and(|last| last != flow)) {
        return Ok(());
    }
    // The service clears up after the one it has.
    service.cancel(&instance, flow);
    if last.is_none() {
        let still = || service.flow(&instance).is_none();
        given_up(db, emitter, data_dir, &instance, &still).await;
    }
    Ok(())
}

/// The user says that a sign-in is done which Codeg can't tell.
#[codeg_macros::boxed_async]
pub async fn agent_auth_confirm_core(
    service: &SignInService,
    instance: AgentInstanceId,
    flow: Option<u64>,
) -> Result<SignInFlow, AppCommandError> {
    service
        .confirm(&instance, flow)
        .await
        .map_err(command_error)
}

/// How the sign-in stands, or how the last one ended, for a client that was
/// away while it went on; `None` when this process knows of none.
pub fn agent_auth_flow_core(
    service: &SignInService,
    instance: AgentInstanceId,
) -> Option<SignInFlow> {
    service.flow(&instance)
}

/// Sign the account of `launch` out with nothing running on it.
///
/// An agent over ACP keeps its login in memory and writes it back when it
/// refreshes it, so its sessions on the source end first, those that are gone
/// from every list but not yet from the computer too, and none starts until the
/// login is gone. A native driver's restart as after a sign-in.
pub(super) async fn sign_out_quietly(
    service: &SignInService,
    manager: &ConnectionManager,
    launch: &ResolvedLaunch,
) -> Result<(), SignInError> {
    let kind = launch.instance.kind();
    if catalog::record(kind).is_some_and(|record| record.protocol.is_native()) {
        return service.sign_out(launch).await;
    }
    // Before its sessions are looked up: one that starts meanwhile would have
    // the login too.
    let _lockout = manager.lock_out_new_connections().await;
    manager.disconnect_source(&launch.instance).await;
    service.sign_out(launch).await
}

/// Sign a login out; the source stays. Only one with a folder of its own that
/// no other source runs in: nothing else is signed out with it.
#[codeg_macros::boxed_async]
pub async fn agent_auth_sign_out_core(
    service: &SignInService,
    manager: &ConnectionManager,
    db: &AppDatabase,
    data_dir: &Path,
    emitter: &EventEmitter,
    instance: AgentInstanceId,
) -> Result<(), AppCommandError> {
    check_sign_out(db, data_dir, &instance).await?;
    let launch = launch_to_sign_out(db, data_dir, &instance)
        .await
        .map_err(AppCommandError::configuration_invalid)?;
    let done = sign_out_quietly(service, manager, &launch).await.map_err(command_error);
    // One that failed may have been half way.
    service.look_again(&instance).await;
    announce(emitter, instance.kind());
    done
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_auth_start(
    service: tauri::State<'_, std::sync::Arc<SignInService>>,
    instance: AgentInstanceId,
    interaction: Option<SignInInteraction>,
) -> Result<SignInFlow, AppCommandError> {
    agent_auth_start_core(&service, instance, interaction, ClientOrigin::Desktop).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_auth_submit_code(
    service: tauri::State<'_, std::sync::Arc<SignInService>>,
    instance: AgentInstanceId,
    flow: Option<u64>,
    code: String,
) -> Result<SignInFlow, AppCommandError> {
    agent_auth_submit_code_core(&service, instance, flow, code).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_auth_confirm(
    service: tauri::State<'_, std::sync::Arc<SignInService>>,
    instance: AgentInstanceId,
    flow: Option<u64>,
) -> Result<SignInFlow, AppCommandError> {
    agent_auth_confirm_core(&service, instance, flow).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_auth_cancel(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    service: tauri::State<'_, std::sync::Arc<SignInService>>,
    instance: AgentInstanceId,
    flow: Option<u64>,
) -> Result<(), AppCommandError> {
    let data_dir = crate::commands::sources::app_data_dir(&app);
    let emitter = EventEmitter::from_app(&app);
    agent_auth_cancel_core(&service, &db, &data_dir, &emitter, instance, flow).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_auth_sign_out(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    service: tauri::State<'_, std::sync::Arc<SignInService>>,
    manager: tauri::State<'_, ConnectionManager>,
    instance: AgentInstanceId,
) -> Result<(), AppCommandError> {
    let data_dir = crate::commands::sources::app_data_dir(&app);
    agent_auth_sign_out_core(
        &service,
        &manager,
        &db,
        &data_dir,
        &EventEmitter::from_app(&app),
        instance,
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_auth_flow(
    service: tauri::State<'_, std::sync::Arc<SignInService>>,
    instance: AgentInstanceId,
) -> Result<Option<SignInFlow>, AppCommandError> {
    Ok(agent_auth_flow_core(&service, instance))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_error::AppErrorCode;

    #[test]
    fn errors_keep_their_codes() {
        let instance: AgentInstanceId = "codex@work".parse().unwrap();
        let resolve = command_error(SignInError::Resolve("Codex CLI is disabled".into()));
        assert!(matches!(resolve.code, AppErrorCode::ConfigurationInvalid));
        let not_running = command_error(SignInError::NotRunning(instance.clone()));
        assert!(matches!(not_running.code, AppErrorCode::NotFound));
        let no_code = command_error(SignInError::NoCode(instance));
        assert!(matches!(no_code.code, AppErrorCode::InvalidInput));
        let in_flight = command_error(SignInError::CodeInFlight("codex".parse().unwrap()));
        assert!(matches!(in_flight.code, AppErrorCode::InvalidInput));
        let refused = command_error(SignInError::Code("expired".into()));
        assert!(matches!(refused.code, AppErrorCode::AuthenticationFailed));
        assert_eq!(
            refused.i18n_key.as_deref(),
            Some("AgentAuth.errors.codeRefused")
        );
        assert_eq!(refused.i18n_params.unwrap()["reason"], "expired");
        let signed_out = command_error(SignInError::SignOut("codex could not sign out".into()));
        assert!(matches!(signed_out.code, AppErrorCode::TaskExecutionFailed));
    }

    /// What `src/lib/api/agent-auth.ts` sends reads as the arguments.
    #[test]
    fn the_frontend_interaction_deserializes() {
        let terminal: SignInInteraction =
            serde_json::from_value(serde_json::json!({ "type": "terminal", "command": "" }))
                .unwrap();
        assert!(matches!(terminal, SignInInteraction::Terminal { .. }));
        let code: SignInInteraction = serde_json::from_value(
            serde_json::json!({ "type": "device_code", "url": "", "user_code": "" }),
        )
        .unwrap();
        assert!(matches!(code, SignInInteraction::DeviceCode { .. }));
        let none: Option<SignInInteraction> =
            serde_json::from_value(serde_json::Value::Null).unwrap();
        assert!(none.is_none());
    }
}
