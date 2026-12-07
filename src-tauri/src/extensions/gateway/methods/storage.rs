//! The extension's key-value storage (plan §6.2 `storage/*`).
//!
//! Owner after wave 0: M3. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.

use codeg_extension::api::storage::{
    StorageDeleteParams, StorageGetParams, StorageGetResult, StorageKeysParams, StorageKeysResult,
    StorageSetParams,
};
use codeg_extension::api::{DeleteResult, EmptyResult};
use codeg_extension::{ExtError, ExtResult};

use crate::extensions::gateway::MethodContext;

/// `storage/get`. Reads a value from the caller's key-value storage (the database table K0b-root added; namespace = the calling instance).
pub async fn get(cx: &MethodContext<'_>, params: StorageGetParams) -> ExtResult<StorageGetResult> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

/// `storage/set`. Writes a value: at most 256 KB per value, 5 MB per instance, checked on write (plan §6.2).
pub async fn set(cx: &MethodContext<'_>, params: StorageSetParams) -> ExtResult<EmptyResult> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

/// `storage/delete`. Deletes a value.
pub async fn delete(
    cx: &MethodContext<'_>,
    params: StorageDeleteParams,
) -> ExtResult<DeleteResult> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

/// `storage/keys`. Lists the caller's storage keys.
pub async fn keys(
    cx: &MethodContext<'_>,
    params: StorageKeysParams,
) -> ExtResult<StorageKeysResult> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "M3: pending"]
    async fn methods_storage_round_trip_in_callers_namespace() {
        // set/get/keys/delete round trip; another instance does not see the keys.
    }

    #[tokio::test]
    #[ignore = "M3: pending"]
    async fn methods_storage_value_and_total_limits() {
        // A value over 256 KB, and writes beyond 5 MB in total: invalid_params; nothing written.
    }
}
