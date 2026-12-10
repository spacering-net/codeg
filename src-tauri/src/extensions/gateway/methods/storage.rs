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
//! keys and values together (bytes of the key plus bytes of the value's
//! JSON text) and at most [`MAX_STORAGE_KEYS`] keys (`rate_limited`, the
//! contract's code). The uninstall deletes an instance's rows (I0).

use codeg_extension::api::storage::{
    is_valid_storage_key, StorageDeleteParams, StorageGetParams, StorageGetResult,
    StorageKeysParams, StorageKeysResult, StorageSetParams, MAX_STORAGE_TOTAL_BYTES,
    MAX_STORAGE_VALUE_BYTES,
};
use codeg_extension::api::{DeleteResult, EmptyResult};
use codeg_extension::protocol::MAX_MESSAGE_BYTES;
use codeg_extension::{ExtError, ExtResult};
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ActiveValue, ColumnTrait, ConnectionTrait, DatabaseTransaction, DbBackend, DbErr, EntityTrait,
    QueryFilter, QuerySelect, Statement, TransactionTrait,
};

use crate::db::entities::extension_storage;
use crate::extensions::gateway::MethodContext;

/// The most keys one instance may keep. Counting the keys' bytes in the
/// total already bounds them; this keeps the per-write total query and
/// `storage/keys` small as well (a 5 MB total of one-byte values would
/// otherwise be hundreds of thousands of rows).
pub const MAX_STORAGE_KEYS: i64 = 10_000;

/// How much of the protocol's message limit a `storage/keys` answer may
/// take, in bytes of JSON; the rest is headroom for the envelope. Keys past
/// it (only reachable with long keys full of characters JSON escapes) are
/// left out of the answer.
const KEYS_BUDGET_BYTES: usize = MAX_MESSAGE_BYTES - 64 * 1024;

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
/// writers of the same instance are serialized), then the total (keys and
/// values) and the key count are read and the transaction rolled back when
/// either is over its limit. Errors: `invalid_params` (key, value over
/// 256 KB), `rate_limited` (the instance would hold more than 5 MB or more
/// than [`MAX_STORAGE_KEYS`] keys), `internal` (database).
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

    let (total, keys) = usage(&txn, &instance_id).await.map_err(db_error)?;
    if total > MAX_STORAGE_TOTAL_BYTES as i64 {
        txn.rollback().await.map_err(db_error)?;
        return Err(ExtError::rate_limited(format!(
            "the extension's storage would hold {total} bytes of keys and values; at most {MAX_STORAGE_TOTAL_BYTES} are allowed"
        )));
    }
    if keys > MAX_STORAGE_KEYS {
        txn.rollback().await.map_err(db_error)?;
        return Err(ExtError::rate_limited(format!(
            "the extension's storage would hold {keys} keys; at most {MAX_STORAGE_KEYS} are allowed"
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
/// SQL `LIKE`, whose `%`, `_` and case folding would not be literal). At
/// most [`KEYS_BUDGET_BYTES`] of JSON: the first keys in order that fit.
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
    keys.truncate(keys_within(&keys, KEYS_BUDGET_BYTES));
    Ok(StorageKeysResult { keys })
}

/// How many of `keys`, from the first, fit in `budget` bytes of JSON array.
fn keys_within(keys: &[String], budget: usize) -> usize {
    let mut used: usize = 2; // `[` and `]`
    for (index, key) in keys.iter().enumerate() {
        // The JSON string and its comma.
        let size = serde_json::to_string(key).map_or(usize::MAX, |json| json.len());
        used = used.saturating_add(size).saturating_add(1);
        if used > budget {
            return index;
        }
    }
    keys.len()
}

/// What `instance_id` keeps: the bytes of its keys and of its values' JSON
/// text, all together, and how many keys.
async fn usage(txn: &DatabaseTransaction, instance_id: &str) -> Result<(i64, i64), DbErr> {
    let row = txn
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT COALESCE(SUM(LENGTH(CAST(\"key\" AS BLOB)) + LENGTH(CAST(value AS BLOB))), 0) \
             AS total, COUNT(*) AS key_count \
             FROM extension_storage WHERE instance_id = ?",
            [instance_id.into()],
        ))
        .await?;
    match row {
        Some(row) => Ok((
            row.try_get::<i64>("", "total")?,
            row.try_get::<i64>("", "key_count")?,
        )),
        None => Ok((0, 0)),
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
    use sea_orm::{ActiveValue, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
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

        // Keys count too: a three-byte key and a value of 256 KB less three
        // bytes of JSON text make exactly 256 KB each, so twenty fill 5 MB
        // and a twenty-first does not fit.
        let largest = "y".repeat(MAX_STORAGE_VALUE_BYTES - 3 - 2);
        let fits = MAX_STORAGE_TOTAL_BYTES / MAX_STORAGE_VALUE_BYTES;
        for index in 0..fits {
            super::set(&cx, set(&format!("k{index:02}"), json!(largest)))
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
        super::set(&cx, set("k00", json!("small")))
            .await
            .expect("a smaller replacement fits");
        super::set(&cx, set("one-more", json!("z")))
            .await
            .expect("room again");
        let grow = super::set(&cx, set("k00", json!(largest)))
            .await
            .expect_err("growing back is over the total");
        assert!(grow.is(ExtErrorCode::RateLimited), "{grow:?}");
        assert_eq!(
            super::get(&cx, get("k00")).await.expect("get").value,
            Some(json!("small")),
            "the refused replacement kept the old value"
        );
    }

    #[tokio::test]
    async fn methods_storage_counts_key_bytes_and_caps_the_keys() {
        // Many small values with long keys: the keys' bytes count toward the
        // total, and past MAX_STORAGE_KEYS keys a new key is rate_limited
        // while an existing one can still be written.
        let fx = fixture().await;
        let board = fx.activate("acme.board", &[]);
        let call = fx.call(&board);
        let cx = fx.method_cx(&call);

        // A 256-byte key with 768 bytes of value is 1 KB: 5120 of them fill
        // 5 MB, though their values alone take 3.75 MB.
        let long_key = |index: usize| format!("{index:0>256}");
        let value = format!("\"{}\"", "x".repeat(766));
        let fits = MAX_STORAGE_TOTAL_BYTES / 1024;
        let rows: Vec<extension_storage::ActiveModel> = (0..fits)
            .map(|index| extension_storage::ActiveModel {
                id: ActiveValue::NotSet,
                instance_id: ActiveValue::Set("acme.board".to_owned()),
                key: ActiveValue::Set(long_key(index)),
                value: ActiveValue::Set(value.clone()),
                updated_at: ActiveValue::Set(chrono::Utc::now()),
            })
            .collect();
        for chunk in rows.chunks(500) {
            extension_storage::Entity::insert_many(chunk.to_vec())
                .exec(&fx.state.db.conn)
                .await
                .expect("seed");
        }
        // No room left: even a one-byte value no longer fits, though the
        // values alone are far under 5 MB.
        let over = super::set(&cx, set(&long_key(fits), json!(1)))
            .await
            .expect_err("the keys' bytes count");
        assert!(over.is(ExtErrorCode::RateLimited), "{over:?}");

        // The key cap: a fresh instance seeded with MAX_STORAGE_KEYS short
        // keys.
        let other = fx.activate("acme.other", &[]);
        let other_call = fx.call(&other);
        let other_cx = fx.method_cx(&other_call);
        let rows: Vec<extension_storage::ActiveModel> = (0..super::MAX_STORAGE_KEYS)
            .map(|index| extension_storage::ActiveModel {
                id: ActiveValue::NotSet,
                instance_id: ActiveValue::Set("acme.other".to_owned()),
                key: ActiveValue::Set(format!("k{index}")),
                value: ActiveValue::Set("1".to_owned()),
                updated_at: ActiveValue::Set(chrono::Utc::now()),
            })
            .collect();
        for chunk in rows.chunks(500) {
            extension_storage::Entity::insert_many(chunk.to_vec())
                .exec(&fx.state.db.conn)
                .await
                .expect("seed");
        }
        let refused = super::set(&other_cx, set("one-more", json!(1)))
            .await
            .expect_err("over the key cap");
        assert!(refused.is(ExtErrorCode::RateLimited), "{refused:?}");
        assert!(
            !super::get(&other_cx, get("one-more"))
                .await
                .expect("get")
                .found
        );
        super::set(&other_cx, set("k0", json!(2)))
            .await
            .expect("an existing key is still written");
        let listed = super::keys(&other_cx, StorageKeysParams::default())
            .await
            .expect("keys");
        assert_eq!(listed.keys.len() as i64, super::MAX_STORAGE_KEYS);
    }

    #[test]
    fn methods_storage_keys_answer_fits_the_budget() {
        let keys: Vec<String> = ["a", "b\"c", "d"].iter().map(|k| k.to_string()).collect();
        // `["a","b\"c","d"]`: 2 + 4 + 7 + 4 bytes with the commas counted.
        assert_eq!(super::keys_within(&keys, 17), 3);
        assert_eq!(super::keys_within(&keys, 16), 2);
        assert_eq!(super::keys_within(&keys, 6), 1);
        assert_eq!(super::keys_within(&keys, 5), 0);
    }
}
