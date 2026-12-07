//! The extension's own secrets (plan §6.2 `secrets/*`; not the settings' secret fields, plan §8.2).
//!
//! Owner after wave 0: M3. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.
//!
//! The values live where the installer keeps every extension secret
//! (`SecretStore::Secrets`): the system keyring on the desktop (service
//! `codeg-ext`, account `<instance>:<key>`), `data/<ext>/secrets.json` on a
//! server, created owner-only and rewritten under a per-instance lock. Each
//! key is recorded in the secret key index under `extensions.lock` before its
//! value is written, so an uninstall can delete it. All of that is the
//! installer's: it owns the one `SecretBackend` (whose file locks must be
//! shared by every writer) and the lock, and runs the blocking work off the
//! async threads (CCR M3-1).
//!
//! The key rule (`[A-Za-z0-9_.-]{1,128}`) is part of the params type
//! (`SettingKey`), so a bad key is refused as `invalid_params` while the
//! params are read, before any handler runs. Values are never logged and
//! never put into an error message.

use std::sync::Arc;

use codeg_extension::api::storage::{
    SecretDeleteParams, SecretGetParams, SecretGetResult, SecretSetParams, MAX_SECRET_VALUE_BYTES,
};
use codeg_extension::api::{DeleteResult, EmptyResult};
use codeg_extension::settings::SecretValue;
use codeg_extension::{ExtError, ExtResult};

use crate::extensions::gateway::MethodContext;

/// `secrets/get`. Reads a secret: keyring service `codeg-ext`, account `<instance>:<key>` on the desktop; `data/<ext>/secrets.json` (private, per-extension lock) on a server (plan §6.2). Never logged.
///
/// Errors: `internal` when the store cannot be read (a denied keychain, an
/// unreadable file) — never answered as "no value".
pub async fn get(cx: &MethodContext<'_>, params: SecretGetParams) -> ExtResult<SecretGetResult> {
    // CCR(M3-1): `GatewayDeps::installer` and `ExtensionInstaller::get_own_secret`.
    let value = cx
        .deps
        .installer
        .get_own_secret(cx.instance(), &params.key)
        .await
        .map_err(ExtError::from)?;
    Ok(SecretGetResult {
        value: value.map(SecretValue::into_inner),
    })
}

/// `secrets/set`. Writes a secret (key `[A-Za-z0-9_.-]{1,128}`).
///
/// Errors: `invalid_params` for a value over [`MAX_SECRET_VALUE_BYTES`]
/// bytes; `invalid_state` while the extension waits for its uninstall
/// cleanup; `not_found` when, by the time the write got `extensions.lock`,
/// the calling activation was revoked or its installed revision is gone;
/// `conflict` when `extensions.lock` stays busy;
/// `internal` when the store fails.
pub async fn set(cx: &MethodContext<'_>, params: SecretSetParams) -> ExtResult<EmptyResult> {
    let SecretSetParams { key, value } = params;
    if value.len() > MAX_SECRET_VALUE_BYTES {
        return Err(ExtError::invalid_params(format!(
            "the secret {key} is {} bytes; at most {MAX_SECRET_VALUE_BYTES} are allowed",
            value.len()
        )));
    }
    // CCR(M3-1), amended by CCR(M3-3): `ExtensionInstaller::set_own_secret`
    // records the key in the index (under `extensions.lock`) before it writes
    // the value, and first re-checks under that lock that the caller still
    // stands: `still_current` (this host's gate) and, for an installed
    // instance, a record whose revision is the caller's (another host sharing
    // the data directory may have uninstalled or reinstalled it). A write
    // whose call was dropped on revocation may reach the lock only after an
    // uninstall finished its cleanup, and must not put the secret back.
    let gate = Arc::clone(&cx.deps.gate);
    let activation = cx.activation().clone();
    let still_current: Box<dyn Fn() -> bool + Send> = Box::new(move || gate.is_valid(&activation));
    cx.deps
        .installer
        .set_own_secret(
            cx.instance(),
            &key,
            SecretValue::new(value),
            cx.active.revision.clone(),
            still_current,
        )
        .await
        .map_err(ExtError::from)?;
    Ok(EmptyResult {})
}

/// `secrets/delete`. Deletes a secret.
///
/// `deleted: false` when the key had no value. Errors: `internal` when the
/// store fails.
pub async fn delete(cx: &MethodContext<'_>, params: SecretDeleteParams) -> ExtResult<DeleteResult> {
    // CCR(M3-1): `ExtensionInstaller::delete_own_secret`.
    let deleted = cx
        .deps
        .installer
        .delete_own_secret(cx.instance(), &params.key)
        .await
        .map_err(ExtError::from)?;
    Ok(DeleteResult { deleted })
}

// These tests run the server backend: they rely on CCR M3-1's test build of
// the installer using `FileSecrets` (never the system keyring), and on I0's
// `FileSecrets` and own-secret methods. The writers are development links
// (`dev:`): the fixture keeps no install records, and `set_own_secret` wants
// an installed caller's record to still hold its revision (CCR M3-3), while a
// link (in memory, one host's) only needs the gate.
#[cfg(test)]
mod tests {
    use codeg_extension::api::storage::{
        SecretDeleteParams, SecretGetParams, SecretSetParams, MAX_SECRET_VALUE_BYTES,
    };
    use codeg_extension::gate::ExpectedActivation;
    use codeg_extension::runtime::InboundDispatcher;
    use codeg_extension::settings::{SecretStore, SettingKey};
    use codeg_extension::testing::instance;
    use codeg_extension::ExtErrorCode;
    use serde_json::json;

    use crate::extensions::gateway::testkit::fixture;

    fn key(name: &str) -> SettingKey {
        SettingKey::new(name).expect("a valid key")
    }

    #[tokio::test]
    async fn methods_secrets_round_trip_on_server_file() {
        // Server mode: set/get/delete in data/<ext>/secrets.json, created private.
        let fx = fixture().await;
        let board = fx.activate("dev:acme.board", &[]);
        let other = fx.activate("dev:acme.other", &[]);
        let call = fx.call(&board);
        let other_call = fx.call(&other);
        let cx = fx.method_cx(&call);
        let other_cx = fx.method_cx(&other_call);

        let missing = super::get(&cx, SecretGetParams { key: key("token") })
            .await
            .expect("get");
        assert_eq!(missing.value, None);

        super::set(
            &cx,
            SecretSetParams {
                key: key("token"),
                value: "s3cret".to_owned(),
            },
        )
        .await
        .expect("set");
        let read = super::get(&cx, SecretGetParams { key: key("token") })
            .await
            .expect("get");
        assert_eq!(read.value.as_deref(), Some("s3cret"));

        let file = fx
            .state
            .extensions
            .layout()
            .secrets_file(&instance("dev:acme.board"), SecretStore::Secrets);
        assert!(file.is_file(), "{} was written", file.display());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file)
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "owner-only from the start");
        }

        // Another instance has its own namespace.
        let foreign = super::get(&other_cx, SecretGetParams { key: key("token") })
            .await
            .expect("get");
        assert_eq!(foreign.value, None);

        let deleted = super::delete(&cx, SecretDeleteParams { key: key("token") })
            .await
            .expect("delete");
        assert!(deleted.deleted);
        let again = super::delete(&cx, SecretDeleteParams { key: key("token") })
            .await
            .expect("delete");
        assert!(!again.deleted, "nothing left to delete");
        assert_eq!(
            super::get(&cx, SecretGetParams { key: key("token") })
                .await
                .expect("get")
                .value,
            None
        );

        // A write from a revoked activation (its call dropped on revocation,
        // the write still queued) is refused under the lock (CCR M3-3).
        let _ = fx
            .gateway
            .deps()
            .gate
            .revoke(&instance("dev:acme.board"), &ExpectedActivation::Current);
        let error = super::set(
            &cx,
            SecretSetParams {
                key: key("late"),
                value: "late".to_owned(),
            },
        )
        .await
        .expect_err("a revoked activation writes nothing");
        assert!(error.is(ExtErrorCode::NotFound), "{error:?}");
    }

    #[tokio::test]
    async fn methods_secrets_concurrent_writes_do_not_lose_keys() {
        // Ten concurrent sets of different keys: all ten present afterwards.
        let fx = fixture().await;
        let board = fx.activate("dev:acme.board", &[]);
        let call = fx.call(&board);
        let cx = fx.method_cx(&call);

        let writes = (0..10).map(|index| {
            super::set(
                &cx,
                SecretSetParams {
                    key: key(&format!("key{index}")),
                    value: format!("value{index}"),
                },
            )
        });
        for result in futures::future::join_all(writes).await {
            result.expect("set");
        }

        for index in 0..10 {
            let read = super::get(
                &cx,
                SecretGetParams {
                    key: key(&format!("key{index}")),
                },
            )
            .await
            .expect("get");
            assert_eq!(read.value, Some(format!("value{index}")), "key{index}");
        }
    }

    #[tokio::test]
    async fn methods_secrets_key_rule() {
        // A key with a space or over 128 chars: invalid_params.
        let fx = fixture().await;
        let board = fx.activate("acme.board", &[]);

        let too_long = "k".repeat(129);
        for bad in ["a b", "a:b", "", too_long.as_str()] {
            let error = fx
                .gateway
                .dispatch(
                    fx.call(&board),
                    "secrets/set",
                    json!({ "key": bad, "value": "x" }),
                )
                .await
                .expect_err("a bad key");
            assert!(error.is(ExtErrorCode::InvalidParams), "{bad:?}: {error:?}");
        }
        let longest = "k".repeat(128);
        assert!(
            SettingKey::new(&longest).is_ok(),
            "128 characters are allowed"
        );

        // The value limit is the handler's, before the store is touched.
        let call = fx.call(&board);
        let cx = fx.method_cx(&call);
        let error = super::set(
            &cx,
            SecretSetParams {
                key: key("token"),
                value: "v".repeat(MAX_SECRET_VALUE_BYTES + 1),
            },
        )
        .await
        .expect_err("a value over the limit");
        assert!(error.is(ExtErrorCode::InvalidParams));
        assert!(
            !error.message.contains("vvvv"),
            "the value never reaches the error"
        );
        let file = fx
            .state
            .extensions
            .layout()
            .secrets_file(&instance("acme.board"), SecretStore::Secrets);
        assert!(!file.exists(), "nothing was written");
    }
}
