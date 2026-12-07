//! The extension's own secrets (plan §6.2 `secrets/*`; not the settings' secret fields, plan §8.2).
//!
//! Owner after wave 0: M3. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.

use codeg_extension::api::storage::{
    SecretDeleteParams, SecretGetParams, SecretGetResult, SecretSetParams,
};
use codeg_extension::api::{DeleteResult, EmptyResult};
use codeg_extension::{ExtError, ExtResult};

use crate::extensions::gateway::MethodContext;

/// `secrets/get`. Reads a secret: keyring service `codeg-ext`, account `<instance>:<key>` on the desktop; `data/<ext>/secrets.json` (private, per-extension lock) on a server (plan §6.2). Never logged.
pub async fn get(cx: &MethodContext<'_>, params: SecretGetParams) -> ExtResult<SecretGetResult> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

/// `secrets/set`. Writes a secret (key `[A-Za-z0-9_.-]{1,128}`).
pub async fn set(cx: &MethodContext<'_>, params: SecretSetParams) -> ExtResult<EmptyResult> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

/// `secrets/delete`. Deletes a secret.
pub async fn delete(cx: &MethodContext<'_>, params: SecretDeleteParams) -> ExtResult<DeleteResult> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "M3: pending"]
    async fn methods_secrets_round_trip_on_server_file() {
        // Server mode: set/get/delete in data/<ext>/secrets.json, created private.
    }

    #[tokio::test]
    #[ignore = "M3: pending"]
    async fn methods_secrets_concurrent_writes_do_not_lose_keys() {
        // Ten concurrent sets of different keys: all ten present afterwards.
    }

    #[tokio::test]
    #[ignore = "M3: pending"]
    async fn methods_secrets_key_rule() {
        // A key with a space or over 128 chars: invalid_params.
    }
}
