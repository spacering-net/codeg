//! Sign-in flows (DESIGN §8A; task B8): start, hand over a pasted code,
//! cancel. Each command is a `_core` fn over the [`SignInService`], shared by
//! its Tauri command (the desktop webview: a local client) and its web
//! handler (`web::handlers::agent_auth`, which tells local from remote by the
//! request); the frontend calls them through `src/lib/api/agent-auth.ts` and
//! follows the `agent-sign-in-flow` event.

use codeg_protocol::agent::{AgentInstanceId, SignInFlow, SignInInteraction};

use crate::agent_auth::{ClientOrigin, SignInError, SignInService};
use crate::app_error::AppCommandError;

fn command_error(err: SignInError) -> AppCommandError {
    match err {
        SignInError::Resolve(message) => AppCommandError::configuration_invalid(message),
        SignInError::NotRunning(_) => AppCommandError::not_found(err.to_string()),
        SignInError::NoCode(_) => AppCommandError::invalid_input(err.to_string()),
        SignInError::Code(_) => AppCommandError::authentication_failed(err.to_string()),
        SignInError::CodeInFlight(_) => AppCommandError::invalid_input(err.to_string()),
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
    service
        .start(instance, interaction, origin)
        .await
        .map_err(command_error)
}

/// Hand the code the user pasted to the running sign-in.
#[codeg_macros::boxed_async]
pub async fn agent_auth_submit_code_core(
    service: &SignInService,
    instance: AgentInstanceId,
    code: String,
) -> Result<SignInFlow, AppCommandError> {
    service
        .submit_code(&instance, &code)
        .await
        .map_err(command_error)
}

/// Cancel the running sign-in; nothing when none runs.
pub fn agent_auth_cancel_core(
    service: &SignInService,
    instance: AgentInstanceId,
) -> Result<(), AppCommandError> {
    service.cancel(&instance);
    Ok(())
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
    code: String,
) -> Result<SignInFlow, AppCommandError> {
    agent_auth_submit_code_core(&service, instance, code).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_auth_cancel(
    service: tauri::State<'_, std::sync::Arc<SignInService>>,
    instance: AgentInstanceId,
) -> Result<(), AppCommandError> {
    agent_auth_cancel_core(&service, instance)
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
