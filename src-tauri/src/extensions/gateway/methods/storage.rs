//! The extension's key-value storage (plan §6.2 `storage/*`).
//!
//! Owner after wave 0: M3. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.
//!
//! One row of `extension_storage` per (instance, key), the value kept as its
//! JSON text (`contract-draft/db.md` §2). The namespace is the calling
//! instance's display form (`acme.board`, `dev:acme.board`), always from the
//! call's authenticated identity. The limits are checked on write, inside
//! the write's transaction: a value at most [`MAX_STORAGE_VALUE_BYTES`]
//! (`invalid_params`), an instance at most [`MAX_STORAGE_TOTAL_BYTES`] in all
//! (`rate_limited`, the contract's code), both in bytes of JSON text. The
//! uninstall deletes an instance's rows (I0).

use codeg_extension::api::storage::{
    is_valid_storage_key, StorageDeleteParams, StorageGetParams, StorageGetResult,
    StorageKeysParams, StorageKeysResult, StorageSetParams, MAX_STORAGE_TOTAL_BYTES,
    MAX_STORAGE_VALUE_BYTES,
};
use codeg_extension::api::{DeleteResult, EmptyResult};
use codeg_extension::{ExtError, ExtResult};
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ActiveValue, ColumnTrait, ConnectionTrait, DatabaseTransaction, DbBackend, DbErr, EntityTrait,
    QueryFilter, QuerySelect, Statement, TransactionTrait,
};

use crate::db::entities::extension_storage;
use crate::extensions::gateway::MethodContext;

/// `storage/get`. Reads a value from the caller's key-value storage (the database table K0b-root added; namespace = the calling instance).
///
/// Errors: `invalid_params` for an invalid key; `internal` when the database
/// fails or holds a value that is not JSON.
pub async fn get(cx: &MethodContext<'_>, params: StorageGetParams) -> ExtResult<StorageGetResult> {
    check_key(&params.key)?;
    let row = extension_storage::Entity::find()
        .filter(extension_storage::Column::InstanceId.eq(cx.instance().to_string()))
        .filter(extension_storage::Column::Key.eq(params.key.as_str()))
        .one(&cx.deps.services.db.conn)
        .await
        .map_err(db_error)?;
    match row {
        None => Ok(StorageGetResult {
            found: false,
            value: None,
        }),
        Some(row) => {
            let value = serde_json::from_str(&row.value).map_err(|error| {
                ExtError::internal(format!(
                    "the stored value of {:?} is not JSON: {error}",
                    params.key
                ))
            })?;
            Ok(StorageGetResult {
                found: true,
                value: Some(value),
            })
        }
    }
}

/// `storage/set`. Writes a value: at most 256 KB per value, 5 MB per instance, checked on write (plan §6.2).
///
/// The write and the check of the instance's total run in one transaction:
/// the row is upserted first (which takes SQLite's write lock, so concurrent
/// writers of the same instance are serialized), then the total is summed
/// and the transaction rolled back when it is over the limit. Errors:
/// `invalid_params` (key, value over 256 KB), `rate_limited` (the instance
/// would hold more than 5 MB), `internal` (database).
pub async fn set(cx: &MethodContext<'_>, params: StorageSetParams) -> ExtResult<EmptyResult> {
    check_key(&params.key)?;
    let text = serde_json::to_string(&params.value)
        .map_err(|error| ExtError::invalid_params(format!("the value is not JSON: {error}")))?;
    if text.len() > MAX_STORAGE_VALUE_BYTES {
        return Err(ExtError::invalid_params(format!(
            "the value is {} bytes of JSON; at most {MAX_STORAGE_VALUE_BYTES} are allowed",
            text.len()
        )));
    }
    let instance_id = cx.instance().to_string();

    let txn = cx.deps.services.db.conn.begin().await.map_err(db_error)?;
    extension_storage::Entity::insert(extension_storage::ActiveModel {
        id: ActiveValue::NotSet,
        instance_id: ActiveValue::Set(instance_id.clone()),
        key: ActiveValue::Set(params.key.clone()),
        value: ActiveValue::Set(text),
        updated_at: ActiveValue::Set(chrono::Utc::now()),
    })
    .on_conflict(
        OnConflict::columns([
            extension_storage::Column::InstanceId,
            extension_storage::Column::Key,
        ])
        .update_columns([
            extension_storage::Column::Value,
            extension_storage::Column::UpdatedAt,
        ])
        .to_owned(),
    )
    .exec(&txn)
    .await
    .map_err(db_error)?;

    let total = total_bytes(&txn, &instance_id).await.map_err(db_error)?;
    if total > MAX_STORAGE_TOTAL_BYTES as i64 {
        txn.rollback().await.map_err(db_error)?;
        return Err(ExtError::rate_limited(format!(
            "the extension's storage would hold {total} bytes; at most {MAX_STORAGE_TOTAL_BYTES} are allowed"
        )));
    }
    txn.commit().await.map_err(db_error)?;
    Ok(EmptyResult {})
}

/// `storage/delete`. Deletes a value.
///
/// `deleted: false` when the key had no value. Errors: `invalid_params` for
/// an invalid key; `internal` (database).
pub async fn delete(
    cx: &MethodContext<'_>,
    params: StorageDeleteParams,
) -> ExtResult<DeleteResult> {
    check_key(&params.key)?;
    let result = extension_storage::Entity::delete_many()
        .filter(extension_storage::Column::InstanceId.eq(cx.instance().to_string()))
        .filter(extension_storage::Column::Key.eq(params.key.as_str()))
        .exec(&cx.deps.services.db.conn)
        .await
        .map_err(db_error)?;
    Ok(DeleteResult {
        deleted: result.rows_affected > 0,
    })
}

/// `storage/keys`. Lists the caller's storage keys.
///
/// Sorted by byte order; `prefix` is matched literally (in Rust, not with
/// SQL `LIKE`, whose `%`, `_` and case folding would not be literal).
pub async fn keys(
    cx: &MethodContext<'_>,
    params: StorageKeysParams,
) -> ExtResult<StorageKeysResult> {
    let mut keys: Vec<String> = extension_storage::Entity::find()
        .filter(extension_storage::Column::InstanceId.eq(cx.instance().to_string()))
        .select_only()
        .column(extension_storage::Column::Key)
        .into_tuple()
        .all(&cx.deps.services.db.conn)
        .await
        .map_err(db_error)?;
    if let Some(prefix) = params.prefix.as_deref() {
        keys.retain(|key| key.starts_with(prefix));
    }
    keys.sort();
    Ok(StorageKeysResult { keys })
}

/// The bytes of JSON text `instance_id` keeps, all values together.
async fn total_bytes(txn: &DatabaseTransaction, instance_id: &str) -> Result<i64, DbErr> {
    let row = txn
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT COALESCE(SUM(LENGTH(CAST(value AS BLOB))), 0) AS total \
             FROM extension_storage WHERE instance_id = ?",
            [instance_id.into()],
        ))
        .await?;
    match row {
        Some(row) => row.try_get::<i64>("", "total"),
        None => Ok(0),
    }
}

fn check_key(key: &str) -> ExtResult<()> {
    if is_valid_storage_key(key) {
        Ok(())
    } else {
        Err(ExtError::invalid_params(
            "a storage key is 1 to 256 bytes without control characters",
        ))
    }
}

fn db_error(error: DbErr) -> ExtError {
    ExtError::internal(format!("extension storage: {error}"))
}

#[cfg(test)]
mod tests {
    use codeg_extension::api::storage::{
        StorageDeleteParams, StorageGetParams, StorageKeysParams, StorageSetParams,
        MAX_STORAGE_TOTAL_BYTES, MAX_STORAGE_VALUE_BYTES,
    };
    use codeg_extension::ExtErrorCode;
    use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
    use serde_json::{json, Value};

    use crate::db::entities::extension_storage;
    use crate::extensions::gateway::testkit::fixture;

    fn set(key: &str, value: Value) -> StorageSetParams {
        StorageSetParams {
            key: key.to_owned(),
            value,
        }
    }

    fn get(key: &str) -> StorageGetParams {
        StorageGetParams {
            key: key.to_owned(),
        }
    }

    #[tokio::test]
    async fn methods_storage_round_trip_in_callers_namespace() {
        // set/get/keys/delete round trip; another instance does not see the keys.
        let fx = fixture().await;
        let board = fx.activate("acme.board", &[]);
        let other = fx.activate("dev:acme.board", &[]);
        let board_call = fx.call(&board);
        let other_call = fx.call(&other);
        let cx = fx.method_cx(&board_call);
        let other_cx = fx.method_cx(&other_call);

        let missing = super::get(&cx, get("columns")).await.expect("get");
        assert!(!missing.found);
        assert_eq!(missing.value, None);

        super::set(&cx, set("columns", json!(["todo", "done"])))
            .await
            .expect("set");
        super::set(&cx, set("filter/status", Value::Null))
            .await
            .expect("set null");
        super::set(&cx, set("a%b", json!(1))).await.expect("set");
        super::set(&cx, set("columns", json!(["todo", "doing", "done"])))
            .await
            .expect("overwrite");

        let read = super::get(&cx, get("columns")).await.expect("get");
        assert!(read.found);
        assert_eq!(read.value, Some(json!(["todo", "doing", "done"])));
        let null = super::get(&cx, get("filter/status")).await.expect("get");
        assert!(null.found, "a stored null is found");
        assert_eq!(null.value, Some(Value::Null));

        let all = super::keys(&cx, StorageKeysParams::default())
            .await
            .expect("keys");
        assert_eq!(all.keys, vec!["a%b", "columns", "filter/status"]);
        let filtered = super::keys(
            &cx,
            StorageKeysParams {
                prefix: Some("filter/".to_owned()),
            },
        )
        .await
        .expect("keys");
        assert_eq!(filtered.keys, vec!["filter/status"]);
        let literal = super::keys(
            &cx,
            StorageKeysParams {
                prefix: Some("A%".to_owned()),
            },
        )
        .await
        .expect("keys");
        assert!(
            literal.keys.is_empty(),
            "the prefix is literal and case-sensitive"
        );

        // The development link is another namespace.
        assert!(
            !super::get(&other_cx, get("columns"))
                .await
                .expect("get")
                .found
        );
        assert!(super::keys(&other_cx, StorageKeysParams::default())
            .await
            .expect("keys")
            .keys
            .is_empty());
        assert!(
            !super::delete(
                &other_cx,
                StorageDeleteParams {
                    key: "columns".to_owned()
                }
            )
            .await
            .expect("delete")
            .deleted
        );

        assert!(
            super::delete(
                &cx,
                StorageDeleteParams {
                    key: "columns".to_owned()
                }
            )
            .await
            .expect("delete")
            .deleted
        );
        assert!(!super::get(&cx, get("columns")).await.expect("get").found);
        assert!(
            !super::delete(
                &cx,
                StorageDeleteParams {
                    key: "columns".to_owned()
                }
            )
            .await
            .expect("delete")
            .deleted
        );

        let rows = extension_storage::Entity::find()
            .all(&fx.state.db.conn)
            .await
            .expect("rows");
        assert!(rows.iter().all(|row| row.instance_id == "acme.board"));

        let bad_key = super::get(&cx, get("a\nb")).await.expect_err("bad key");
        assert!(bad_key.is(ExtErrorCode::InvalidParams));
        let empty_key = super::set(&cx, set("", json!(1)))
            .await
            .expect_err("empty key");
        assert!(empty_key.is(ExtErrorCode::InvalidParams));
    }

    #[tokio::test]
    async fn methods_storage_value_and_total_limits() {
        // A value over 256 KB: invalid_params; writes beyond 5 MB in total:
        // rate_limited (the contract's code, `api/storage.rs`); nothing
        // written either way.
        let fx = fixture().await;
        let board = fx.activate("acme.board", &[]);
        let call = fx.call(&board);
        let cx = fx.method_cx(&call);
        let count = || async {
            extension_storage::Entity::find()
                .filter(extension_storage::Column::InstanceId.eq("acme.board"))
                .count(&fx.state.db.conn)
                .await
                .expect("count")
        };

        // A JSON string's text is its characters plus two quotes.
        let too_big = "x".repeat(MAX_STORAGE_VALUE_BYTES - 1);
        let refused = super::set(&cx, set("big", json!(too_big)))
            .await
            .expect_err("over 256 KB");
        assert!(refused.is(ExtErrorCode::InvalidParams), "{refused:?}");
        assert_eq!(count().await, 0);

        // Exactly 256 KB each: twenty fit in 5 MB, the twenty-first does not.
        let largest = "y".repeat(MAX_STORAGE_VALUE_BYTES - 2);
        let fits = MAX_STORAGE_TOTAL_BYTES / MAX_STORAGE_VALUE_BYTES;
        for index in 0..fits {
            super::set(&cx, set(&format!("k{index}"), json!(largest)))
                .await
                .expect("within the total");
        }
        assert_eq!(count().await, fits as u64);

        let over = super::set(&cx, set("one-more", json!("z")))
            .await
            .expect_err("over 5 MB");
        assert!(over.is(ExtErrorCode::RateLimited), "{over:?}");
        assert_eq!(count().await, fits as u64, "the refused write left nothing");
        assert!(
            !super::get(&cx, get("one-more")).await.expect("get").found,
            "rolled back"
        );

        // Replacing a value counts the new value instead of the old one.
        super::set(&cx, set("k0", json!("small")))
            .await
            .expect("a smaller replacement fits");
        super::set(&cx, set("one-more", json!("z")))
            .await
            .expect("room again");
        let grow = super::set(&cx, set("k0", json!(largest)))
            .await
            .expect_err("growing back is over the total");
        assert!(grow.is(ExtErrorCode::RateLimited), "{grow:?}");
        assert_eq!(
            super::get(&cx, get("k0")).await.expect("get").value,
            Some(json!("small")),
            "the refused replacement kept the old value"
        );
    }
}
