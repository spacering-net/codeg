//! The browsers that use direct access, each with its own token
//! (`direct_device`). The shared access token is only exchanged for a device
//! token; removing a device revokes that browser alone. Tokens arrive here
//! already hashed. Devices that stay away for 90 days of this computer
//! running with direct access on are removed, like relay devices (see
//! [`relay_service::INACTIVE_LIMIT_HOURS`]).

use chrono::{DateTime, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ColumnTrait, Condition, DatabaseConnection, DbErr,
    EntityTrait, ExprTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Set,
    TransactionTrait,
};

use crate::db::entities::direct_device;
use crate::db::error::DbError;
use crate::db::service::push_service;
use crate::db::service::relay_service::{self, INACTIVE_LIMIT_HOURS};

/// At most this many direct-access devices; registering another is refused
/// until some are removed.
pub const DIRECT_DEVICES_MAX: u64 = 64;

/// What a newly registered browser is stored with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDirectDevice {
    pub name: String,
    pub user_agent: String,
    /// Base64url SHA-256 of the device token.
    pub token_hash: String,
    /// The phone's other device it joins (`direct_device.device_group`).
    pub device_group: Option<String>,
}

/// A token hash another device already has is refused (`Conflict`).
fn conflict_or(err: DbErr) -> DbError {
    if matches!(
        err.sql_err(),
        Some(sea_orm::SqlErr::UniqueConstraintViolation(_))
    ) {
        DbError::Conflict("the device token is already registered".to_string())
    } else {
        err.into()
    }
}

/// Stores a newly registered browser. The cap ([`DIRECT_DEVICES_MAX`]) is
/// the caller's to check with [`count_direct_devices`] first.
#[codeg_macros::boxed_async]
pub async fn insert_direct_device(
    conn: &DatabaseConnection,
    device: NewDirectDevice,
) -> Result<direct_device::Model, DbError> {
    let model = direct_device::ActiveModel {
        id: NotSet,
        name: Set(device.name.trim().to_string()),
        user_agent: Set(device.user_agent),
        token_hash: Set(device.token_hash),
        created_at: Set(Utc::now()),
        last_seen_at: Set(None),
        inactive_hours: Set(0),
        counted_hour: Set(0),
        device_group: Set(device.device_group),
    }
    .insert(conn)
    .await
    .map_err(conflict_or)?;
    Ok(model)
}

#[codeg_macros::boxed_async]
pub async fn count_direct_devices(conn: &DatabaseConnection) -> Result<u64, DbError> {
    Ok(direct_device::Entity::find().count(conn).await?)
}

/// The devices, in the order they registered.
#[codeg_macros::boxed_async]
pub async fn list_direct_devices(
    conn: &DatabaseConnection,
) -> Result<Vec<direct_device::Model>, DbError> {
    Ok(direct_device::Entity::find()
        .order_by_asc(direct_device::Column::Id)
        .all(conn)
        .await?)
}

/// The device a token belongs to, by the token's hash.
#[codeg_macros::boxed_async]
pub async fn find_direct_device_by_token_hash(
    conn: &DatabaseConnection,
    hash: &str,
) -> Result<Option<direct_device::Model>, DbError> {
    Ok(direct_device::Entity::find()
        .filter(direct_device::Column::TokenHash.eq(hash))
        .one(conn)
        .await?)
}

#[codeg_macros::boxed_async]
pub async fn get_direct_device(
    conn: &DatabaseConnection,
    id: i32,
) -> Result<Option<direct_device::Model>, DbError> {
    Ok(direct_device::Entity::find_by_id(id).one(conn).await?)
}

/// The devices of `group` (one phone's ways in), in the order they were
/// added.
#[codeg_macros::boxed_async]
pub async fn direct_devices_in_group(
    conn: &DatabaseConnection,
    group: &str,
) -> Result<Vec<direct_device::Model>, DbError> {
    Ok(direct_device::Entity::find()
        .filter(direct_device::Column::DeviceGroup.eq(group))
        .order_by_asc(direct_device::Column::Id)
        .all(conn)
        .await?)
}

/// Puts a device into `group`. `false` when it is gone.
#[codeg_macros::boxed_async]
pub async fn set_direct_device_group(
    conn: &DatabaseConnection,
    id: i32,
    group: &str,
) -> Result<bool, DbError> {
    let result = direct_device::Entity::update_many()
        .set(direct_device::ActiveModel {
            device_group: Set(Some(group.to_string())),
            ..Default::default()
        })
        .filter(direct_device::Column::Id.eq(id))
        .exec(conn)
        .await?;
    Ok(result.rows_affected > 0)
}

/// Removes a device and its push subscription (deleted here as well as by
/// the foreign key's cascade). `false` when it was not there.
#[codeg_macros::boxed_async]
pub async fn delete_direct_device(conn: &DatabaseConnection, id: i32) -> Result<bool, DbError> {
    let txn = conn.begin().await?;
    let result = direct_device::Entity::delete_by_id(id).exec(&txn).await?;
    push_service::delete_for_devices(&txn, &[], &[id]).await?;
    txn.commit().await?;
    Ok(result.rows_affected > 0)
}

/// Removes every device; the ids removed, so their connections can be
/// closed. A device registered meanwhile is not among them and stays.
#[codeg_macros::boxed_async]
pub async fn delete_all_direct_devices(conn: &DatabaseConnection) -> Result<Vec<i32>, DbError> {
    let ids: Vec<i32> = direct_device::Entity::find()
        .select_only()
        .column(direct_device::Column::Id)
        .order_by_asc(direct_device::Column::Id)
        .into_tuple()
        .all(conn)
        .await?;
    if ids.is_empty() {
        return Ok(ids);
    }
    let txn = conn.begin().await?;
    direct_device::Entity::delete_many()
        .filter(direct_device::Column::Id.is_in(ids.iter().copied()))
        .exec(&txn)
        .await?;
    push_service::delete_for_devices(&txn, &[], &ids).await?;
    txn.commit().await?;
    Ok(ids)
}

/// Records that a request of the device was let in, and that it is no
/// longer inactive. `false` when the device is gone: the request must be
/// refused. Once this wrote the row, [`delete_stale_direct_device`] no
/// longer matches it.
#[codeg_macros::boxed_async]
pub async fn touch_direct_device(conn: &DatabaseConnection, id: i32) -> Result<bool, DbError> {
    let result = direct_device::Entity::update_many()
        .set(direct_device::ActiveModel {
            last_seen_at: Set(Some(Utc::now())),
            inactive_hours: Set(0),
            ..Default::default()
        })
        .filter(direct_device::Column::Id.eq(id))
        .exec(conn)
        .await?;
    Ok(result.rows_affected > 0)
}

/// Marks the devices with a WebSocket open right now as seen, so one that
/// stays connected for months never looks inactive. Devices that are gone
/// are skipped.
#[codeg_macros::boxed_async]
pub async fn touch_direct_devices(conn: &DatabaseConnection, ids: &[i32]) -> Result<(), DbError> {
    if ids.is_empty() {
        return Ok(());
    }
    direct_device::Entity::update_many()
        .set(direct_device::ActiveModel {
            last_seen_at: Set(Some(Utc::now())),
            inactive_hours: Set(0),
            ..Default::default()
        })
        .filter(direct_device::Column::Id.is_in(ids.iter().copied()))
        .exec(conn)
        .await?;
    Ok(())
}

/// Which of `ids` are still stored, ascending: a runtime closes the
/// connections of the others (removed by another runtime).
#[codeg_macros::boxed_async]
pub async fn existing_direct_device_ids(
    conn: &DatabaseConnection,
    ids: &[i32],
) -> Result<Vec<i32>, DbError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(direct_device::Entity::find()
        .select_only()
        .column(direct_device::Column::Id)
        .filter(direct_device::Column::Id.is_in(ids.iter().copied()))
        .order_by_asc(direct_device::Column::Id)
        .into_tuple::<i32>()
        .all(conn)
        .await?)
}

/// Not seen within the last hour (or never since registering).
fn direct_device_away(now: DateTime<Utc>) -> Condition {
    Condition::any()
        .add(direct_device::Column::LastSeenAt.is_null())
        .add(direct_device::Column::LastSeenAt.lt(relay_service::inactive_seen_cutoff(now)))
}

/// Counts `hour` (hours since the Unix epoch) as inactive for every device
/// not seen within the last hour, once per hour across runtimes. Runs while
/// direct access is on. The number of devices counted.
#[codeg_macros::boxed_async]
pub async fn count_inactive_direct_devices(
    conn: &DatabaseConnection,
    hour: i64,
) -> Result<u64, DbError> {
    let result = direct_device::Entity::update_many()
        .col_expr(
            direct_device::Column::InactiveHours,
            Expr::col(direct_device::Column::InactiveHours).add(1),
        )
        .col_expr(direct_device::Column::CountedHour, Expr::value(hour))
        .filter(direct_device::Column::CountedHour.lt(hour))
        .filter(direct_device_away(Utc::now()))
        .exec(conn)
        .await?;
    Ok(result.rows_affected)
}

/// The devices due for removal: inactive for [`INACTIVE_LIMIT_HOURS`] and
/// not seen within the last hour.
#[codeg_macros::boxed_async]
pub async fn stale_direct_device_ids(conn: &DatabaseConnection) -> Result<Vec<i32>, DbError> {
    Ok(direct_device::Entity::find()
        .select_only()
        .column(direct_device::Column::Id)
        .filter(direct_device::Column::InactiveHours.gte(INACTIVE_LIMIT_HOURS))
        .filter(direct_device_away(Utc::now()))
        .order_by_asc(direct_device::Column::Id)
        .into_tuple::<i32>()
        .all(conn)
        .await?)
}

/// Removes a device found by [`stale_direct_device_ids`], checking again in
/// the same statement that it is still due. `true` only when this removed
/// it; only then does the caller close its connections.
#[codeg_macros::boxed_async]
pub async fn delete_stale_direct_device(
    conn: &DatabaseConnection,
    id: i32,
) -> Result<bool, DbError> {
    let txn = conn.begin().await?;
    let result = direct_device::Entity::delete_many()
        .filter(direct_device::Column::Id.eq(id))
        .filter(direct_device::Column::InactiveHours.gte(INACTIVE_LIMIT_HOURS))
        .filter(direct_device_away(Utc::now()))
        .exec(&txn)
        .await?;
    let removed = result.rows_affected > 0;
    if removed {
        push_service::delete_for_devices(&txn, &[], &[id]).await?;
    }
    txn.commit().await?;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;

    #[tokio::test]
    async fn a_group_lists_its_members_only() {
        let db = fresh_in_memory_db().await;
        let a = insert_direct_device(
            &db.conn,
            NewDirectDevice {
                device_group: Some("g1".into()),
                ..device(1)
            },
        )
        .await
        .unwrap();
        let b = insert_direct_device(&db.conn, device(2)).await.unwrap();
        assert_eq!(a.device_group.as_deref(), Some("g1"));
        assert!(set_direct_device_group(&db.conn, b.id, "g2").await.unwrap());
        assert!(!set_direct_device_group(&db.conn, 999, "g2").await.unwrap());
        let ids = |devices: Vec<direct_device::Model>| -> Vec<i32> {
            devices.into_iter().map(|d| d.id).collect()
        };
        assert_eq!(
            ids(direct_devices_in_group(&db.conn, "g1").await.unwrap()),
            vec![a.id]
        );
        assert_eq!(
            ids(direct_devices_in_group(&db.conn, "g2").await.unwrap()),
            vec![b.id]
        );
        assert!(direct_devices_in_group(&db.conn, "none")
            .await
            .unwrap()
            .is_empty());
    }

    fn device(n: u32) -> NewDirectDevice {
        NewDirectDevice {
            name: format!("Browser {n}"),
            user_agent: "Mozilla/5.0 (Macintosh)".into(),
            token_hash: format!("hash-{n}"),
            device_group: None,
        }
    }

    async fn set_activity(
        conn: &DatabaseConnection,
        id: i32,
        inactive_hours: i32,
        seen_hours_ago: Option<i64>,
    ) {
        direct_device::Entity::update_many()
            .set(direct_device::ActiveModel {
                inactive_hours: Set(inactive_hours),
                last_seen_at: Set(seen_hours_ago.map(|h| Utc::now() - Duration::hours(h))),
                ..Default::default()
            })
            .filter(direct_device::Column::Id.eq(id))
            .exec(conn)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn devices_are_registered_found_by_token_hash_and_listed() {
        let db = fresh_in_memory_db().await;
        assert_eq!(count_direct_devices(&db.conn).await.unwrap(), 0);
        let first = insert_direct_device(
            &db.conn,
            NewDirectDevice {
                name: " Laptop ".into(),
                ..device(1)
            },
        )
        .await
        .unwrap();
        let second = insert_direct_device(&db.conn, device(2)).await.unwrap();
        assert_eq!(first.name, "Laptop");
        assert_eq!(first.user_agent, "Mozilla/5.0 (Macintosh)");
        assert_eq!(first.token_hash, "hash-1");
        assert_eq!(first.last_seen_at, None);
        assert_eq!((first.inactive_hours, first.counted_hour), (0, 0));

        assert_eq!(count_direct_devices(&db.conn).await.unwrap(), 2);
        assert_eq!(
            list_direct_devices(&db.conn)
                .await
                .unwrap()
                .iter()
                .map(|d| d.id)
                .collect::<Vec<_>>(),
            vec![first.id, second.id]
        );
        assert_eq!(
            find_direct_device_by_token_hash(&db.conn, "hash-2")
                .await
                .unwrap(),
            Some(second.clone())
        );
        assert_eq!(
            find_direct_device_by_token_hash(&db.conn, "hash-3")
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            get_direct_device(&db.conn, first.id).await.unwrap(),
            Some(first)
        );
        assert_eq!(
            get_direct_device(&db.conn, second.id + 100).await.unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn a_token_hash_names_one_device() {
        let db = fresh_in_memory_db().await;
        insert_direct_device(&db.conn, device(1)).await.unwrap();
        let err = insert_direct_device(
            &db.conn,
            NewDirectDevice {
                name: "Other".into(),
                ..device(1)
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, DbError::Conflict(_)), "{err:?}");
        assert_eq!(count_direct_devices(&db.conn).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn the_count_reaches_the_cap() {
        assert_eq!(DIRECT_DEVICES_MAX, 64);
        let db = fresh_in_memory_db().await;
        for n in 0..DIRECT_DEVICES_MAX as u32 {
            insert_direct_device(&db.conn, device(n)).await.unwrap();
        }
        assert_eq!(
            count_direct_devices(&db.conn).await.unwrap(),
            DIRECT_DEVICES_MAX
        );
    }

    #[tokio::test]
    async fn devices_are_touched_and_removed() {
        let db = fresh_in_memory_db().await;
        let one = insert_direct_device(&db.conn, device(1)).await.unwrap();
        let two = insert_direct_device(&db.conn, device(2)).await.unwrap();
        let three = insert_direct_device(&db.conn, device(3)).await.unwrap();
        set_activity(&db.conn, one.id, 12, Some(4)).await;
        set_activity(&db.conn, two.id, 13, None).await;

        let before = Utc::now();
        assert!(touch_direct_device(&db.conn, one.id).await.unwrap());
        let touched = get_direct_device(&db.conn, one.id).await.unwrap().unwrap();
        assert_eq!(touched.inactive_hours, 0);
        let seen = touched.last_seen_at.expect("seen");
        assert!(seen >= before - Duration::seconds(1), "{seen}");

        touch_direct_devices(&db.conn, &[two.id, three.id + 100])
            .await
            .unwrap();
        touch_direct_devices(&db.conn, &[]).await.unwrap();
        let touched = get_direct_device(&db.conn, two.id).await.unwrap().unwrap();
        assert_eq!(touched.inactive_hours, 0);
        assert!(touched.last_seen_at.is_some());

        assert_eq!(
            existing_direct_device_ids(&db.conn, &[three.id, one.id, three.id + 100])
                .await
                .unwrap(),
            vec![one.id, three.id]
        );
        assert!(existing_direct_device_ids(&db.conn, &[])
            .await
            .unwrap()
            .is_empty());

        assert!(delete_direct_device(&db.conn, two.id).await.unwrap());
        assert!(!delete_direct_device(&db.conn, two.id).await.unwrap());
        assert!(!touch_direct_device(&db.conn, two.id).await.unwrap());
        assert_eq!(
            existing_direct_device_ids(&db.conn, &[one.id, two.id])
                .await
                .unwrap(),
            vec![one.id]
        );

        assert_eq!(
            delete_all_direct_devices(&db.conn).await.unwrap(),
            vec![one.id, three.id]
        );
        assert_eq!(count_direct_devices(&db.conn).await.unwrap(), 0);
        assert!(delete_all_direct_devices(&db.conn)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn only_devices_away_for_an_hour_are_counted_once_per_hour() {
        let db = fresh_in_memory_db().await;
        let never = insert_direct_device(&db.conn, device(1)).await.unwrap();
        let connected = insert_direct_device(&db.conn, device(2)).await.unwrap();
        let away = insert_direct_device(&db.conn, device(3)).await.unwrap();
        assert!(touch_direct_device(&db.conn, connected.id).await.unwrap());
        set_activity(&db.conn, away.id, 0, Some(2)).await;

        assert_eq!(
            count_inactive_direct_devices(&db.conn, 500_000)
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            count_inactive_direct_devices(&db.conn, 500_000)
                .await
                .unwrap(),
            0
        );
        let row = get_direct_device(&db.conn, never.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((row.inactive_hours, row.counted_hour), (1, 500_000));
        let row = get_direct_device(&db.conn, connected.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((row.inactive_hours, row.counted_hour), (0, 0));

        assert_eq!(
            count_inactive_direct_devices(&db.conn, 500_001)
                .await
                .unwrap(),
            2
        );
        let row = get_direct_device(&db.conn, away.id).await.unwrap().unwrap();
        assert_eq!((row.inactive_hours, row.counted_hour), (2, 500_001));
    }

    #[tokio::test]
    async fn stale_devices_are_removed_only_while_still_due() {
        let db = fresh_in_memory_db().await;
        let due = insert_direct_device(&db.conn, device(1)).await.unwrap();
        let almost = insert_direct_device(&db.conn, device(2)).await.unwrap();
        let back = insert_direct_device(&db.conn, device(3)).await.unwrap();
        set_activity(&db.conn, due.id, INACTIVE_LIMIT_HOURS, Some(3)).await;
        set_activity(&db.conn, almost.id, INACTIVE_LIMIT_HOURS - 1, None).await;
        set_activity(&db.conn, back.id, INACTIVE_LIMIT_HOURS, Some(0)).await;

        assert_eq!(
            stale_direct_device_ids(&db.conn).await.unwrap(),
            vec![due.id]
        );
        assert!(!delete_stale_direct_device(&db.conn, almost.id)
            .await
            .unwrap());
        assert!(!delete_stale_direct_device(&db.conn, back.id).await.unwrap());

        // Selected, then the browser comes back before the delete.
        assert!(touch_direct_device(&db.conn, due.id).await.unwrap());
        assert!(!delete_stale_direct_device(&db.conn, due.id).await.unwrap());

        set_activity(&db.conn, due.id, INACTIVE_LIMIT_HOURS, None).await;
        assert!(delete_stale_direct_device(&db.conn, due.id).await.unwrap());
        assert!(!delete_stale_direct_device(&db.conn, due.id).await.unwrap());
        assert!(!touch_direct_device(&db.conn, due.id).await.unwrap());
        assert_eq!(count_direct_devices(&db.conn).await.unwrap(), 2);
    }
}
