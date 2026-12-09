//! `contrib/request` for the phase-two mount points (plan §8.5): the
//! frontend's `extensions_contrib_request` → the extension's process.
//!
//! Owner after K2: B1 (slash commands and attachment sources are the first
//! users; B3, B4, B6 and B7 call the same function).
//!
//! What [`contrib_request`] does, in order: the instance must be active and
//! declare a contribution of `kind.contribution()` with `id` (`not_found`
//! otherwise); `ensure_running` its activation; send `contrib/request
//! {kind, id, input}` with `CONTRIB_REQUEST_TIMEOUT`; read the answer with
//! `codeg_extension::mounts::validate_contrib_result` and return its
//! validated value as `CallOutcome::Ok` (an invalid answer, or the
//! extension's error, is `CallOutcome::Error`). Late answers after a
//! revocation are the runtime's to drop; the frontend drops answers for a
//! context it has left.

use std::sync::Arc;

use codeg_extension::cli_wire::CallOutcome;
use codeg_extension::ids::InstanceId;
use codeg_extension::manifest::Contributes;
use codeg_extension::mounts::{validate_contrib_result, ContribKind};
use codeg_extension::protocol::{ContribRequestParams, CONTRIB_REQUEST, CONTRIB_REQUEST_TIMEOUT};
use codeg_extension::runtime::{ActivationSource, ExtensionLifecycle, RequestOptions};
use codeg_extension::{ExtError, ExtResult};
use serde_json::Value;

use super::ExtensionHost;

/// Sends one mount point request to `instance`'s process.
///
/// Errors (the command's own failure, not the extension's answer):
/// `not_found` (not active, or no such declaration), `unavailable` (the
/// process could not start).
pub async fn contrib_request(
    host: &ExtensionHost,
    instance: &InstanceId,
    kind: ContribKind,
    id: String,
    input: Option<Value>,
) -> ExtResult<CallOutcome> {
    let activations = host.activations();
    let lifecycle = host.lifecycle();
    request_with(
        activations.as_ref(),
        lifecycle.as_ref(),
        instance,
        kind,
        id,
        input,
    )
    .await
}

/// [`contrib_request`] against explicit activation and lifecycle sources
/// (the tests' doubles).
async fn request_with(
    activations: &dyn ActivationSource,
    lifecycle: &dyn ExtensionLifecycle,
    instance: &InstanceId,
    kind: ContribKind,
    id: String,
    input: Option<Value>,
) -> ExtResult<CallOutcome> {
    let active = {
        let set = activations.current();
        let active = set
            .get(instance)
            .ok_or_else(|| ExtError::not_found(format!("extension {instance} is not active")))?;
        if !declares(&active.manifest.contributes, kind, &id) {
            return Err(ExtError::not_found(format!(
                "extension {instance} declares no {} {id:?}",
                kind.as_str()
            )));
        }
        Arc::clone(active)
    };
    let handle = lifecycle
        .ensure_running(&active.activation)
        .await
        .map_err(ExtError::from)?;
    let params = serde_json::to_value(ContribRequestParams {
        kind: kind.as_str().to_owned(),
        id,
        input,
    })
    .map_err(|error| ExtError::internal(format!("contrib/request params: {error}")))?;
    let answer = handle
        .request(
            CONTRIB_REQUEST,
            params,
            RequestOptions::with_timeout(CONTRIB_REQUEST_TIMEOUT),
        )
        .await;
    let outcome = match answer.and_then(|value| validate_contrib_result(kind, value)) {
        Ok(result) => CallOutcome::Ok {
            value: result.to_value(),
        },
        Err(error) => {
            tracing::debug!(
                target: "codeg_lib::extensions::contributions",
                instance = %instance,
                kind = kind.as_str(),
                code = ?error.code,
                "contrib/request answered with an error"
            );
            CallOutcome::Error { error }
        }
    };
    Ok(outcome)
}

/// Whether `contributes` declares the contribution a `kind` request with
/// this `id` is for (the declarations of `kind.contribution()`).
fn declares(contributes: &Contributes, kind: ContribKind, id: &str) -> bool {
    match kind {
        ContribKind::ToolRender => contributes
            .tool_renderers
            .iter()
            .any(|decl| decl.id.as_str() == id),
        ContribKind::SlashCommand => contributes
            .slash_commands
            .iter()
            .any(|decl| decl.id.as_str() == id),
        ContribKind::AttachmentSearch | ContribKind::AttachmentResolve => contributes
            .attachment_sources
            .iter()
            .any(|decl| decl.id.as_str() == id),
        ContribKind::WorkspaceBadges => contributes
            .workspace_badges
            .iter()
            .any(|decl| decl.id.as_str() == id),
        ContribKind::NewWorkspaceOptions | ContribKind::NewWorkspaceApply => contributes
            .new_workspace_items
            .iter()
            .any(|decl| decl.id.as_str() == id),
        ContribKind::UsageReport => contributes
            .usage_sources
            .iter()
            .any(|decl| decl.id.as_str() == id),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use codeg_extension::manifest::Manifest;
    use codeg_extension::testing::{
        activation, active_extension, minimal_manifest, FakeActivationSource, FakeLifecycle,
        LifecycleCall,
    };
    use codeg_extension::ExtErrorCode;
    use serde_json::json;

    use super::*;

    /// `id`'s minimal manifest with a slash command `issue` and an
    /// attachment source `tickets`.
    fn mount_manifest(id: &str) -> Arc<Manifest> {
        let mut manifest = (*minimal_manifest(id)).clone();
        manifest.contributes.slash_commands = vec![serde_json::from_value(json!({
            "id": "issue",
            "name": "issue",
            "title": { "en": "Insert issue" }
        }))
        .expect("slash command")];
        manifest.contributes.attachment_sources = vec![serde_json::from_value(json!({
            "id": "tickets",
            "title": { "en": "Tickets" }
        }))
        .expect("attachment source")];
        Arc::new(manifest)
    }

    struct Fixture {
        activations: Arc<FakeActivationSource>,
        lifecycle: Arc<FakeLifecycle>,
        instance: InstanceId,
        act: codeg_extension::ids::ActivationRef,
    }

    fn fixture() -> Fixture {
        let activations = FakeActivationSource::new();
        let lifecycle = FakeLifecycle::new();
        let act = activation("acme.board", "a1");
        activations.activate(active_extension(act.clone(), mount_manifest("acme.board")));
        Fixture {
            activations,
            lifecycle,
            instance: act.instance.clone(),
            act,
        }
    }

    async fn ask(
        f: &Fixture,
        instance: &InstanceId,
        kind: ContribKind,
        id: &str,
        input: Option<Value>,
    ) -> ExtResult<CallOutcome> {
        request_with(
            f.activations.as_ref(),
            f.lifecycle.as_ref(),
            instance,
            kind,
            id.to_owned(),
            input,
        )
        .await
    }

    fn ensure_running_calls(lifecycle: &FakeLifecycle) -> usize {
        lifecycle
            .calls()
            .iter()
            .filter(|call| matches!(call, LifecycleCall::EnsureRunning { .. }))
            .count()
    }

    #[tokio::test]
    async fn contrib_request_refuses_an_undeclared_contribution() {
        let f = fixture();

        // Not declared at all.
        let error = ask(&f, &f.instance, ContribKind::SlashCommand, "x", None)
            .await
            .expect_err("undeclared");
        assert!(error.is(ExtErrorCode::NotFound), "{error:?}");

        // Declared, but as another kind of contribution.
        let error = ask(&f, &f.instance, ContribKind::SlashCommand, "tickets", None)
            .await
            .expect_err("wrong kind");
        assert!(error.is(ExtErrorCode::NotFound), "{error:?}");

        // Not active.
        let other = activation("acme.other", "a1").instance;
        let error = ask(&f, &other, ContribKind::SlashCommand, "issue", None)
            .await
            .expect_err("inactive");
        assert!(error.is(ExtErrorCode::NotFound), "{error:?}");

        assert_eq!(ensure_running_calls(&f.lifecycle), 0);
        assert!(f.lifecycle.runtime_for(&f.act).requests().is_empty());
    }

    #[tokio::test]
    async fn contrib_request_returns_the_validated_answer() {
        let f = fixture();
        let runtime = f.lifecycle.runtime_for(&f.act);

        runtime.reply(
            CONTRIB_REQUEST,
            json!({ "kind": "insertText", "text": "ACME-42" }),
        );
        let outcome = ask(&f, &f.instance, ContribKind::SlashCommand, "issue", None)
            .await
            .expect("sent");
        match outcome {
            CallOutcome::Ok { value } => {
                assert_eq!(value, json!({ "kind": "insertText", "text": "ACME-42" }));
            }
            other => panic!("unexpected {other:?}"),
        }

        // Not a `SlashCommandResult`: the extension's answer is an error
        // outcome, not the command's failure.
        runtime.reply(CONTRIB_REQUEST, json!({ "kind": "sendPrompt" }));
        let outcome = ask(&f, &f.instance, ContribKind::SlashCommand, "issue", None)
            .await
            .expect("sent");
        match outcome {
            CallOutcome::Error { error } => {
                assert!(error.is(ExtErrorCode::InternalError), "{error:?}");
            }
            other => panic!("unexpected {other:?}"),
        }

        // Over a limit.
        runtime.reply(
            CONTRIB_REQUEST,
            json!({ "kind": "insertText", "text": "x".repeat(256 * 1024 + 1) }),
        );
        let outcome = ask(&f, &f.instance, ContribKind::SlashCommand, "issue", None)
            .await
            .expect("sent");
        assert!(matches!(outcome, CallOutcome::Error { .. }), "{outcome:?}");
        assert_eq!(ensure_running_calls(&f.lifecycle), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn contrib_request_sends_kind_id_and_input() {
        let f = fixture();
        let runtime = f.lifecycle.runtime_for(&f.act);
        runtime.reply(CONTRIB_REQUEST, json!({ "items": [] }));

        let outcome = ask(
            &f,
            &f.instance,
            ContribKind::AttachmentSearch,
            "tickets",
            Some(json!({ "query": "acme", "folderId": "7" })),
        )
        .await
        .expect("sent");
        match outcome {
            CallOutcome::Ok { value } => assert_eq!(value, json!({ "items": [] })),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            runtime.requests_for(CONTRIB_REQUEST),
            [json!({
                "kind": "attachmentSearch",
                "id": "tickets",
                "input": { "query": "acme", "folderId": "7" }
            })]
        );

        // The request waits the contrib timeout (30 s), no longer.
        runtime.hold(CONTRIB_REQUEST);
        let started = tokio::time::Instant::now();
        let outcome = ask(
            &f,
            &f.instance,
            ContribKind::AttachmentResolve,
            "tickets",
            Some(json!({ "itemId": "1" })),
        )
        .await
        .expect("sent");
        match outcome {
            CallOutcome::Error { error } => assert!(error.is(ExtErrorCode::Timeout), "{error:?}"),
            other => panic!("unexpected {other:?}"),
        }
        assert!(started.elapsed() >= CONTRIB_REQUEST_TIMEOUT);
        assert!(started.elapsed() < CONTRIB_REQUEST_TIMEOUT + Duration::from_secs(1));
        let sent = runtime.requests_for(CONTRIB_REQUEST);
        assert_eq!(
            sent.last(),
            Some(&json!({
                "kind": "attachmentResolve",
                "id": "tickets",
                "input": { "itemId": "1" }
            }))
        );
    }

    #[tokio::test]
    async fn contrib_request_extension_error_is_an_error_outcome() {
        let f = fixture();
        let runtime = f.lifecycle.runtime_for(&f.act);
        runtime.fail(CONTRIB_REQUEST, ExtError::internal("boom"));

        let outcome = ask(&f, &f.instance, ContribKind::SlashCommand, "issue", None)
            .await
            .expect("the command itself succeeds");
        match outcome {
            CallOutcome::Error { error } => {
                assert!(error.is(ExtErrorCode::InternalError), "{error:?}");
                assert_eq!(error.message, "boom");
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
