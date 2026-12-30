//! What relay access keeps in the database: the self-hosted relays
//! (`relay_endpoint`), the devices paired through a relay (`relay_device`),
//! their Web Push subscriptions (`relay_push_subscription`) and the
//! settings in `app_metadata` (`relay_srn_enabled`, `relay_srn_region`,
//! `relay_srn_account_auto_approve`, `relay_use_proxy`, the cached region
//! list). Keys and tokens never come here in the clear: a relay's access key
//! lives in the system keyring, a device's reconnect token arrives already
//! hashed.

use chrono::{DateTime, Duration, Utc};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ColumnTrait, Condition, DatabaseConnection, DbErr,
    EntityTrait, ExprTrait, IntoActiveModel, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect,
    Set, TransactionTrait,
};

use crate::db::entities::{direct_device, relay_device, relay_endpoint, relay_push_subscription};
use crate::db::error::DbError;
use crate::db::service::{app_metadata_service, push_service};

/// `app_metadata` key of the SpaceRing-hosted relay's switch.
pub const RELAY_SRN_ENABLED_KEY: &str = "relay_srn_enabled";
/// `app_metadata` key of the selected SpaceRing region's id. Independent of
/// the SpaceRing account: signing out or in keeps it.
pub const RELAY_SRN_REGION_KEY: &str = "relay_srn_region";
/// `app_metadata` key of the last region list fetched from SpaceRing (JSON).
pub const RELAY_SRN_REGIONS_KEY: &str = "relay_srn_regions";
/// `app_metadata` key of the switch letting devices of this computer's
/// SpaceRing account pair without asking the person at it.
pub const RELAY_SRN_ACCOUNT_AUTO_APPROVE_KEY: &str = "relay_srn_account_auto_approve";
/// `app_metadata` key of whether relays are reached through this computer's
/// proxy settings.
pub const RELAY_USE_PROXY_KEY: &str = "relay_use_proxy";
/// A device that stayed away this many counted hours (90 days of this
/// computer running with the access method on) is removed.
pub const INACTIVE_LIMIT_HOURS: i32 = 2160;

/// Rows seen within the last hour are neither counted as inactive nor
/// removed: the device is around, whatever the counter says.
pub(crate) fn inactive_seen_cutoff(now: DateTime<Utc>) -> DateTime<Utc> {
    now - Duration::hours(1)
}

/// A unique index refusing the write becomes `Conflict`, which no retry
/// resolves; anything else stays a database error.
fn conflict_or(err: DbErr, what: &str) -> DbError {
    if matches!(
        err.sql_err(),
        Some(sea_orm::SqlErr::UniqueConstraintViolation(_))
    ) {
        DbError::Conflict(what.to_string())
    } else {
        err.into()
    }
}

fn required_name(name: &str, what: &str) -> Result<String, DbError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(DbError::Validation(format!("{what} name is required")));
    }
    Ok(trimmed.to_string())
}

// ─── Switches ───────────────────────────────────────────────────────────

/// Read a switch the way the app writes it (`true`/`false`), also accepting
/// `1`/`yes` like the web service's switches; absent means off.
async fn get_switch(conn: &DatabaseConnection, key: &str) -> Result<bool, DbError> {
    let value = app_metadata_service::get_value(conn, key).await?;
    Ok(matches!(
        value.as_deref().map(str::trim),
        Some("true" | "1" | "yes")
    ))
}

async fn set_switch(conn: &DatabaseConnection, key: &str, on: bool) -> Result<(), DbError> {
    app_metadata_service::upsert_value(conn, key, if on { "true" } else { "false" }).await
}

/// Whether the SpaceRing-hosted relay is on. Off until the user turns it
/// on: this Host registers with SpaceRing only then.
#[codeg_macros::boxed_async]
pub async fn get_relay_srn_enabled(conn: &DatabaseConnection) -> Result<bool, DbError> {
    get_switch(conn, RELAY_SRN_ENABLED_KEY).await
}

#[codeg_macros::boxed_async]
pub async fn set_relay_srn_enabled(
    conn: &DatabaseConnection,
    enabled: bool,
) -> Result<(), DbError> {
    set_switch(conn, RELAY_SRN_ENABLED_KEY, enabled).await
}

/// Whether a device that pairs with a pairing ticket of this computer's
/// SpaceRing account is let in without asking. Off until the person turns
/// it on: whoever takes over the account could then control this computer.
#[codeg_macros::boxed_async]
pub async fn get_relay_srn_account_auto_approve(
    conn: &DatabaseConnection,
) -> Result<bool, DbError> {
    get_switch(conn, RELAY_SRN_ACCOUNT_AUTO_APPROVE_KEY).await
}

#[codeg_macros::boxed_async]
pub async fn set_relay_srn_account_auto_approve(
    conn: &DatabaseConnection,
    on: bool,
) -> Result<(), DbError> {
    set_switch(conn, RELAY_SRN_ACCOUNT_AUTO_APPROVE_KEY, on).await
}

/// Whether this computer's connections to its relays follow its proxy
/// settings. On until the person turns it off.
#[codeg_macros::boxed_async]
pub async fn get_relay_use_proxy(conn: &DatabaseConnection) -> Result<bool, DbError> {
    let value = app_metadata_service::get_value(conn, RELAY_USE_PROXY_KEY).await?;
    Ok(!matches!(
        value.as_deref().map(str::trim),
        Some("false" | "0" | "no")
    ))
}

#[codeg_macros::boxed_async]
pub async fn set_relay_use_proxy(conn: &DatabaseConnection, on: bool) -> Result<(), DbError> {
    set_switch(conn, RELAY_USE_PROXY_KEY, on).await
}

/// The selected SpaceRing region; none until the person picks one.
#[codeg_macros::boxed_async]
pub async fn get_relay_srn_region(conn: &DatabaseConnection) -> Result<Option<String>, DbError> {
    let value = app_metadata_service::get_value(conn, RELAY_SRN_REGION_KEY).await?;
    Ok(value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty()))
}

/// Selects a SpaceRing region; `None` (or a blank id) clears the choice.
#[codeg_macros::boxed_async]
pub async fn set_relay_srn_region(
    conn: &DatabaseConnection,
    region: Option<&str>,
) -> Result<(), DbError> {
    match region.map(str::trim).filter(|r| !r.is_empty()) {
        Some(region) => {
            app_metadata_service::upsert_value(conn, RELAY_SRN_REGION_KEY, region).await
        }
        None => app_metadata_service::delete_value(conn, RELAY_SRN_REGION_KEY).await,
    }
}

/// The cached region list (JSON as fetched); none before the first fetch.
#[codeg_macros::boxed_async]
pub async fn get_relay_srn_regions_cache(
    conn: &DatabaseConnection,
) -> Result<Option<String>, DbError> {
    app_metadata_service::get_value(conn, RELAY_SRN_REGIONS_KEY).await
}

#[codeg_macros::boxed_async]
pub async fn set_relay_srn_regions_cache(
    conn: &DatabaseConnection,
    json: &str,
) -> Result<(), DbError> {
    app_metadata_service::upsert_value(conn, RELAY_SRN_REGIONS_KEY, json).await
}

// ─── Self-hosted relays ─────────────────────────────────────────────────

/// The self-hosted relays in list order.
#[codeg_macros::boxed_async]
pub async fn list_relay_endpoints(
    conn: &DatabaseConnection,
) -> Result<Vec<relay_endpoint::Model>, DbError> {
    Ok(relay_endpoint::Entity::find()
        .order_by_asc(relay_endpoint::Column::Position)
        .order_by_asc(relay_endpoint::Column::Id)
        .all(conn)
        .await?)
}

#[codeg_macros::boxed_async]
pub async fn get_relay_endpoint(
    conn: &DatabaseConnection,
    id: i32,
) -> Result<Option<relay_endpoint::Model>, DbError> {
    Ok(relay_endpoint::Entity::find_by_id(id).one(conn).await?)
}

/// Adds a self-hosted relay, enabled, at the end of the list. `url` is the
/// relay's normalized origin. A relay already in the list is refused
/// (`Conflict`): the Host would log in to it twice with the same identity,
/// and each login replaces the other. The unique index on `url` refuses one
/// added by another request between the check and the insert.
#[codeg_macros::boxed_async]
pub async fn insert_relay_endpoint(
    conn: &DatabaseConnection,
    name: &str,
    url: &str,
) -> Result<relay_endpoint::Model, DbError> {
    let name = required_name(name, "Relay")?;
    let url = url.trim();
    if url.is_empty() {
        return Err(DbError::Validation("Relay address is required".into()));
    }
    let existing = relay_endpoint::Entity::find()
        .filter(relay_endpoint::Column::Url.eq(url))
        .one(conn)
        .await?;
    if existing.is_some() {
        return Err(DbError::Conflict(format!("relay {url} is already added")));
    }
    let last_position = relay_endpoint::Entity::find()
        .order_by_desc(relay_endpoint::Column::Position)
        .one(conn)
        .await?
        .map(|m| m.position)
        .unwrap_or(-1);
    let model = relay_endpoint::ActiveModel {
        id: NotSet,
        name: Set(name),
        url: Set(url.to_string()),
        enabled: Set(true),
        position: Set(last_position + 1),
        created_at: Set(Utc::now()),
    }
    .insert(conn)
    .await
    .map_err(|e| conflict_or(e, &format!("relay {url} is already added")))?;
    Ok(model)
}

/// Renames and/or switches a self-hosted relay; `None` leaves that field as
/// it is. `NotFound` if there is no such relay.
#[codeg_macros::boxed_async]
pub async fn update_relay_endpoint(
    conn: &DatabaseConnection,
    id: i32,
    name: Option<String>,
    enabled: Option<bool>,
) -> Result<relay_endpoint::Model, DbError> {
    let name = name.map(|n| required_name(&n, "Relay")).transpose()?;
    let row = relay_endpoint::Entity::find_by_id(id)
        .one(conn)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("relay endpoint {id}")))?;
    if name.is_none() && enabled.is_none() {
        return Ok(row);
    }
    let mut active = row.into_active_model();
    if let Some(name) = name {
        active.name = Set(name);
    }
    if let Some(enabled) = enabled {
        active.enabled = Set(enabled);
    }
    Ok(active.update(conn).await?)
}

/// Removes a self-hosted relay; one that is not there is not an error. Its
/// keyring secret is the caller's to delete.
#[codeg_macros::boxed_async]
pub async fn delete_relay_endpoint(conn: &DatabaseConnection, id: i32) -> Result<(), DbError> {
    relay_endpoint::Entity::delete_by_id(id).exec(conn).await?;
    Ok(())
}

// ─── Paired devices ─────────────────────────────────────────────────────

/// What a newly approved device is stored with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRelayDevice {
    pub name: String,
    pub user_agent: String,
    /// Base64url (no padding) of the device's Noise static public key.
    pub noise_pk: String,
    /// The random id the device presents to a relay when it reconnects.
    pub tag: String,
    /// Base64url SHA-256 of the device's reconnect token.
    pub token_hash: String,
    /// The phone's other device it joins (`relay_device.device_group`).
    pub device_group: Option<String>,
}

/// The paired devices, in the order they paired.
#[codeg_macros::boxed_async]
pub async fn list_relay_devices(
    conn: &DatabaseConnection,
) -> Result<Vec<relay_device::Model>, DbError> {
    Ok(relay_device::Entity::find()
        .order_by_asc(relay_device::Column::Id)
        .all(conn)
        .await?)
}

#[codeg_macros::boxed_async]
pub async fn get_relay_device(
    conn: &DatabaseConnection,
    id: i32,
) -> Result<Option<relay_device::Model>, DbError> {
    Ok(relay_device::Entity::find_by_id(id).one(conn).await?)
}

#[codeg_macros::boxed_async]
pub async fn find_relay_device_by_noise_pk(
    conn: &DatabaseConnection,
    noise_pk: &str,
) -> Result<Option<relay_device::Model>, DbError> {
    Ok(relay_device::Entity::find()
        .filter(relay_device::Column::NoisePk.eq(noise_pk))
        .one(conn)
        .await?)
}

#[codeg_macros::boxed_async]
pub async fn find_relay_device_by_tag(
    conn: &DatabaseConnection,
    tag: &str,
) -> Result<Option<relay_device::Model>, DbError> {
    Ok(relay_device::Entity::find()
        .filter(relay_device::Column::Tag.eq(tag))
        .one(conn)
        .await?)
}

/// Stores a newly approved device. A Noise key or a tag another device
/// already has is refused (`Conflict`): each must name one device only.
#[codeg_macros::boxed_async]
pub async fn insert_relay_device(
    conn: &DatabaseConnection,
    device: NewRelayDevice,
) -> Result<relay_device::Model, DbError> {
    let model = relay_device::ActiveModel {
        id: NotSet,
        name: Set(device.name.trim().to_string()),
        user_agent: Set(device.user_agent),
        noise_pk: Set(device.noise_pk),
        tag: Set(device.tag),
        token_hash: Set(device.token_hash),
        created_at: Set(Utc::now()),
        last_seen_at: Set(None),
        last_relay_id: Set(None),
        inactive_hours: Set(0),
        counted_hour: Set(0),
        device_group: Set(device.device_group),
    }
    .insert(conn)
    .await
    .map_err(|e| conflict_or(e, "the device is already paired"))?;
    Ok(model)
}

/// Stores `device` into its group (`device.device_group`) only while the
/// group has another member, in one write transaction: the insert takes
/// SQLite's write lock first, so a revocation of the group by another
/// process ([`delete_device_group`]) is either seen as committed or waits
/// for this one, and then removes the new row with the rest. `None`: the
/// group has nobody left (or the device names none), and nothing is
/// stored. An error (the database busy) is no admission either.
#[codeg_macros::boxed_async]
pub async fn insert_relay_device_into_live_group(
    conn: &DatabaseConnection,
    device: NewRelayDevice,
) -> Result<Option<relay_device::Model>, DbError> {
    let Some(group) = device.device_group.clone() else {
        return Ok(None);
    };
    let txn = conn.begin().await?;
    let model = relay_device::ActiveModel {
        id: NotSet,
        name: Set(device.name.trim().to_string()),
        user_agent: Set(device.user_agent),
        noise_pk: Set(device.noise_pk),
        tag: Set(device.tag),
        token_hash: Set(device.token_hash),
        created_at: Set(Utc::now()),
        last_seen_at: Set(None),
        last_relay_id: Set(None),
        inactive_hours: Set(0),
        counted_hour: Set(0),
        device_group: Set(Some(group.clone())),
    }
    .insert(&txn)
    .await
    .map_err(|e| conflict_or(e, "the device is already paired"))?;
    let others = relay_device::Entity::find()
        .filter(relay_device::Column::DeviceGroup.eq(group.as_str()))
        .filter(relay_device::Column::Id.ne(model.id))
        .count(&txn)
        .await?
        + direct_device::Entity::find()
            .filter(direct_device::Column::DeviceGroup.eq(group.as_str()))
            .count(&txn)
            .await?;
    if others == 0 {
        txn.rollback().await?;
        return Ok(None);
    }
    txn.commit().await?;
    Ok(Some(model))
}

/// The rows [`delete_device_group`] removed, by kind.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RemovedGroup {
    pub direct: Vec<i32>,
    pub relay: Vec<i32>,
}

/// Removes every device of `group`, direct-access and relay, in one
/// transaction: a member another process added just before goes too.
#[codeg_macros::boxed_async]
pub async fn delete_device_group(
    conn: &DatabaseConnection,
    group: &str,
) -> Result<RemovedGroup, DbError> {
    let txn = conn.begin().await?;
    // A write first (it changes nothing), so the transaction holds SQLite's
    // write lock before it reads: what it reads is what it deletes.
    relay_device::Entity::update_many()
        .col_expr(
            relay_device::Column::DeviceGroup,
            Expr::col(relay_device::Column::DeviceGroup),
        )
        .filter(relay_device::Column::DeviceGroup.eq(group))
        .exec(&txn)
        .await?;
    let direct: Vec<i32> = direct_device::Entity::find()
        .filter(direct_device::Column::DeviceGroup.eq(group))
        .all(&txn)
        .await?
        .into_iter()
        .map(|device| device.id)
        .collect();
    direct_device::Entity::delete_many()
        .filter(direct_device::Column::DeviceGroup.eq(group))
        .exec(&txn)
        .await?;
    let relay: Vec<i32> = relay_device::Entity::find()
        .filter(relay_device::Column::DeviceGroup.eq(group))
        .all(&txn)
        .await?
        .into_iter()
        .map(|device| device.id)
        .collect();
    relay_device::Entity::delete_many()
        .filter(relay_device::Column::DeviceGroup.eq(group))
        .exec(&txn)
        .await?;
    relay_push_subscription::Entity::delete_many()
        .filter(relay_push_subscription::Column::DeviceId.is_in(relay.clone()))
        .exec(&txn)
        .await?;
    push_service::delete_for_devices(&txn, &relay, &direct).await?;
    txn.commit().await?;
    Ok(RemovedGroup { direct, relay })
}

/// The devices of `group` (one phone's ways in), in the order they paired.
#[codeg_macros::boxed_async]
pub async fn relay_devices_in_group(
    conn: &DatabaseConnection,
    group: &str,
) -> Result<Vec<relay_device::Model>, DbError> {
    Ok(relay_device::Entity::find()
        .filter(relay_device::Column::DeviceGroup.eq(group))
        .order_by_asc(relay_device::Column::Id)
        .all(conn)
        .await?)
}

/// Puts a device into `group`. `false` when it is gone.
#[codeg_macros::boxed_async]
pub async fn set_relay_device_group(
    conn: &DatabaseConnection,
    id: i32,
    group: &str,
) -> Result<bool, DbError> {
    let result = relay_device::Entity::update_many()
        .set(relay_device::ActiveModel {
            device_group: Set(Some(group.to_string())),
            ..Default::default()
        })
        .filter(relay_device::Column::Id.eq(id))
        .exec(conn)
        .await?;
    Ok(result.rows_affected > 0)
}

/// Puts these relay and direct-access devices into `group`, making them one
/// phone with its other members, and that phone's push subscriptions one
/// ([`push_service`]), in one transaction. A device gone meanwhile is
/// skipped. Callers hold `web::device_groups::writing`.
#[codeg_macros::boxed_async]
pub async fn join_device_group(
    conn: &DatabaseConnection,
    relay: &[i32],
    direct: &[i32],
    group: &str,
) -> Result<(), DbError> {
    let txn = conn.begin().await?;
    if !relay.is_empty() {
        relay_device::Entity::update_many()
            .set(relay_device::ActiveModel {
                device_group: Set(Some(group.to_string())),
                ..Default::default()
            })
            .filter(relay_device::Column::Id.is_in(relay.iter().copied()))
            .exec(&txn)
            .await?;
    }
    if !direct.is_empty() {
        direct_device::Entity::update_many()
            .set(direct_device::ActiveModel {
                device_group: Set(Some(group.to_string())),
                ..Default::default()
            })
            .filter(direct_device::Column::Id.is_in(direct.iter().copied()))
            .exec(&txn)
            .await?;
    }
    push_service::consolidate_group(&txn, group).await?;
    txn.commit().await?;
    Ok(())
}

/// `NotFound` if there is no such device.
#[codeg_macros::boxed_async]
pub async fn rename_relay_device(
    conn: &DatabaseConnection,
    id: i32,
    name: &str,
) -> Result<relay_device::Model, DbError> {
    let name = required_name(name, "Device")?;
    let row = relay_device::Entity::find_by_id(id)
        .one(conn)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("relay device {id}")))?;
    let mut active = row.into_active_model();
    active.name = Set(name);
    Ok(active.update(conn).await?)
}

/// Removes a device and its push subscriptions (Web Push and native); one
/// that is not there is not an error. The subscriptions are deleted here as
/// well as by the foreign keys' cascade, so they go even on a connection
/// without foreign keys.
#[codeg_macros::boxed_async]
pub async fn delete_relay_device(conn: &DatabaseConnection, id: i32) -> Result<(), DbError> {
    let txn = conn.begin().await?;
    relay_device::Entity::delete_by_id(id).exec(&txn).await?;
    relay_push_subscription::Entity::delete_many()
        .filter(relay_push_subscription::Column::DeviceId.eq(id))
        .exec(&txn)
        .await?;
    push_service::delete_for_devices(&txn, &[id], &[]).await?;
    txn.commit().await?;
    Ok(())
}

/// Records that a connection of the device was just accepted through
/// `relay_id` (`srn`, `own-<id>`), and that it is no longer inactive.
/// `false` when the device is gone (removed meanwhile, or by the cleanup):
/// nothing is written, and the connection must be refused. Once this wrote
/// the row, [`delete_stale_relay_device`] no longer matches it, so a
/// recorded reconnect always wins over the cleanup.
#[codeg_macros::boxed_async]
pub async fn touch_relay_device(
    conn: &DatabaseConnection,
    id: i32,
    relay_id: &str,
) -> Result<bool, DbError> {
    let result = relay_device::Entity::update_many()
        .set(relay_device::ActiveModel {
            last_seen_at: Set(Some(Utc::now())),
            last_relay_id: Set(Some(relay_id.to_string())),
            inactive_hours: Set(0),
            ..Default::default()
        })
        .filter(relay_device::Column::Id.eq(id))
        .exec(conn)
        .await?;
    Ok(result.rows_affected > 0)
}

/// Marks the devices with a tunnel open right now as seen. A connection is
/// recorded once when it opens; this keeps a device that stays connected
/// for months from looking inactive. Devices that are gone are skipped.
#[codeg_macros::boxed_async]
pub async fn touch_relay_devices(conn: &DatabaseConnection, ids: &[i32]) -> Result<(), DbError> {
    if ids.is_empty() {
        return Ok(());
    }
    relay_device::Entity::update_many()
        .set(relay_device::ActiveModel {
            last_seen_at: Set(Some(Utc::now())),
            inactive_hours: Set(0),
            ..Default::default()
        })
        .filter(relay_device::Column::Id.is_in(ids.iter().copied()))
        .exec(conn)
        .await?;
    Ok(())
}

/// Not seen within the last hour (or never since pairing).
fn relay_device_away(now: DateTime<Utc>) -> Condition {
    Condition::any()
        .add(relay_device::Column::LastSeenAt.is_null())
        .add(relay_device::Column::LastSeenAt.lt(inactive_seen_cutoff(now)))
}

/// Counts `hour` (hours since the Unix epoch) as inactive for every device
/// not seen within the last hour, once per hour: a device already counted
/// for `hour` (by this or another runtime) is skipped. Runs while relay
/// access is on, so only the hours it was on count. The number of devices
/// counted.
#[codeg_macros::boxed_async]
pub async fn count_inactive_relay_devices(
    conn: &DatabaseConnection,
    hour: i64,
) -> Result<u64, DbError> {
    let result = relay_device::Entity::update_many()
        .col_expr(
            relay_device::Column::InactiveHours,
            Expr::col(relay_device::Column::InactiveHours).add(1),
        )
        .col_expr(relay_device::Column::CountedHour, Expr::value(hour))
        .filter(relay_device::Column::CountedHour.lt(hour))
        .filter(relay_device_away(Utc::now()))
        .exec(conn)
        .await?;
    Ok(result.rows_affected)
}

/// The devices due for removal: inactive for [`INACTIVE_LIMIT_HOURS`] and
/// not seen within the last hour.
#[codeg_macros::boxed_async]
pub async fn stale_relay_device_ids(conn: &DatabaseConnection) -> Result<Vec<i32>, DbError> {
    Ok(relay_device::Entity::find()
        .select_only()
        .column(relay_device::Column::Id)
        .filter(relay_device::Column::InactiveHours.gte(INACTIVE_LIMIT_HOURS))
        .filter(relay_device_away(Utc::now()))
        .order_by_asc(relay_device::Column::Id)
        .into_tuple::<i32>()
        .all(conn)
        .await?)
}

/// Removes a device found by [`stale_relay_device_ids`], checking again in
/// the same statement that it is still due: a device that connected since
/// (its touch zeroed the counter) stays. `true` only when this removed it;
/// only then does the caller follow up (close its tunnels, tell the lists).
#[codeg_macros::boxed_async]
pub async fn delete_stale_relay_device(
    conn: &DatabaseConnection,
    id: i32,
) -> Result<bool, DbError> {
    let txn = conn.begin().await?;
    let result = relay_device::Entity::delete_many()
        .filter(relay_device::Column::Id.eq(id))
        .filter(relay_device::Column::InactiveHours.gte(INACTIVE_LIMIT_HOURS))
        .filter(relay_device_away(Utc::now()))
        .exec(&txn)
        .await?;
    let removed = result.rows_affected > 0;
    if removed {
        relay_push_subscription::Entity::delete_many()
            .filter(relay_push_subscription::Column::DeviceId.eq(id))
            .exec(&txn)
            .await?;
        push_service::delete_for_devices(&txn, &[id], &[]).await?;
    }
    txn.commit().await?;
    Ok(removed)
}

// ─── Push subscriptions ─────────────────────────────────────────────────

/// A device's Web Push subscription as the device sends it (already
/// validated by the caller).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPushSubscription {
    pub device_id: i32,
    pub endpoint: String,
    /// Base64url of the browser's P-256 public key.
    pub p256dh: String,
    /// Base64url of the browser's auth secret.
    pub auth: String,
    /// The event names to push.
    pub events: Vec<String>,
    pub hide_content: bool,
}

pub(crate) fn events_json(events: &[String]) -> String {
    serde_json::to_string(events).unwrap_or_else(|_| "[]".to_string())
}

async fn find_push_subscription<C: sea_orm::ConnectionTrait>(
    conn: &C,
    device_id: i32,
) -> Result<Option<relay_push_subscription::Model>, DbError> {
    Ok(relay_push_subscription::Entity::find()
        .filter(relay_push_subscription::Column::DeviceId.eq(device_id))
        .one(conn)
        .await?)
}

/// Stores the device's subscription, replacing the one it had: a new
/// subscription starts with no results and not expired. `NotFound` if the
/// device is gone; checked here rather than left to the foreign key, which a
/// connection may not enforce.
#[codeg_macros::boxed_async]
pub async fn upsert_push_subscription(
    conn: &DatabaseConnection,
    sub: NewPushSubscription,
) -> Result<relay_push_subscription::Model, DbError> {
    let txn = conn.begin().await?;
    if relay_device::Entity::find_by_id(sub.device_id)
        .one(&txn)
        .await?
        .is_none()
    {
        return Err(DbError::NotFound(format!("relay device {}", sub.device_id)));
    }
    relay_push_subscription::Entity::insert(relay_push_subscription::ActiveModel {
        id: NotSet,
        device_id: Set(sub.device_id),
        endpoint: Set(sub.endpoint),
        p256dh: Set(sub.p256dh),
        auth: Set(sub.auth),
        events: Set(events_json(&sub.events)),
        hide_content: Set(sub.hide_content),
        created_at: Set(Utc::now()),
        last_ok_at: Set(None),
        last_error: Set(None),
        last_error_at: Set(None),
        expired_at: Set(None),
    })
    .on_conflict(
        OnConflict::column(relay_push_subscription::Column::DeviceId)
            .update_columns([
                relay_push_subscription::Column::Endpoint,
                relay_push_subscription::Column::P256dh,
                relay_push_subscription::Column::Auth,
                relay_push_subscription::Column::Events,
                relay_push_subscription::Column::HideContent,
                relay_push_subscription::Column::CreatedAt,
                relay_push_subscription::Column::LastOkAt,
                relay_push_subscription::Column::LastError,
                relay_push_subscription::Column::LastErrorAt,
                relay_push_subscription::Column::ExpiredAt,
            ])
            .to_owned(),
    )
    .exec(&txn)
    .await?;
    let row = find_push_subscription(&txn, sub.device_id)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("push subscription {}", sub.device_id)))?;
    txn.commit().await?;
    Ok(row)
}

/// The device's subscription, expired or not.
#[codeg_macros::boxed_async]
pub async fn get_push_subscription(
    conn: &DatabaseConnection,
    device_id: i32,
) -> Result<Option<relay_push_subscription::Model>, DbError> {
    find_push_subscription(conn, device_id).await
}

/// Removes the device's subscription; none is not an error.
#[codeg_macros::boxed_async]
pub async fn delete_push_subscription(
    conn: &DatabaseConnection,
    device_id: i32,
) -> Result<(), DbError> {
    relay_push_subscription::Entity::delete_many()
        .filter(relay_push_subscription::Column::DeviceId.eq(device_id))
        .exec(conn)
        .await?;
    Ok(())
}

/// Changes what the device's subscription pushes. `false` when the device
/// has no subscription.
#[codeg_macros::boxed_async]
pub async fn update_push_settings(
    conn: &DatabaseConnection,
    device_id: i32,
    events: Vec<String>,
    hide_content: bool,
) -> Result<bool, DbError> {
    let result = relay_push_subscription::Entity::update_many()
        .set(relay_push_subscription::ActiveModel {
            events: Set(events_json(&events)),
            hide_content: Set(hide_content),
            ..Default::default()
        })
        .filter(relay_push_subscription::Column::DeviceId.eq(device_id))
        .exec(conn)
        .await?;
    Ok(result.rows_affected > 0)
}

/// The subscriptions pushes go to: every one the push service has not
/// declared gone.
#[codeg_macros::boxed_async]
pub async fn list_push_subscriptions(
    conn: &DatabaseConnection,
) -> Result<Vec<relay_push_subscription::Model>, DbError> {
    Ok(relay_push_subscription::Entity::find()
        .filter(relay_push_subscription::Column::ExpiredAt.is_null())
        .order_by_asc(relay_push_subscription::Column::DeviceId)
        .all(conn)
        .await?)
}

/// The device's subscription as it was when it subscribed at `created_at`:
/// subscribing again replaces the row in place with a new `created_at`, so a
/// push sent to the previous subscription no longer matches.
fn same_push_subscription(device_id: i32, created_at: DateTime<Utc>) -> Condition {
    Condition::all()
        .add(relay_push_subscription::Column::DeviceId.eq(device_id))
        .add(relay_push_subscription::Column::CreatedAt.eq(created_at))
}

/// Whether the subscription the device made at `created_at` is still the
/// one pushes go to: not replaced, removed or expired since.
#[codeg_macros::boxed_async]
pub async fn push_subscription_is_current(
    conn: &DatabaseConnection,
    device_id: i32,
    created_at: DateTime<Utc>,
) -> Result<bool, DbError> {
    Ok(relay_push_subscription::Entity::find()
        .filter(same_push_subscription(device_id, created_at))
        .filter(relay_push_subscription::Column::ExpiredAt.is_null())
        .one(conn)
        .await?
        .is_some())
}

/// The push service accepted a push to the subscription the device made at
/// `created_at`: records when, and clears the last error, which only
/// describes the latest push. `false` (nothing written) when that
/// subscription has since been replaced or removed.
#[codeg_macros::boxed_async]
pub async fn record_push_ok(
    conn: &DatabaseConnection,
    device_id: i32,
    created_at: DateTime<Utc>,
) -> Result<bool, DbError> {
    let result = relay_push_subscription::Entity::update_many()
        .set(relay_push_subscription::ActiveModel {
            last_ok_at: Set(Some(Utc::now())),
            last_error: Set(None),
            last_error_at: Set(None),
            ..Default::default()
        })
        .filter(same_push_subscription(device_id, created_at))
        .exec(conn)
        .await?;
    Ok(result.rows_affected > 0)
}

/// A push to the subscription the device made at `created_at` finally
/// failed with `error` (status or network error summary). `expired`
/// (404/410) also marks the subscription gone: nothing is sent to it until
/// the device subscribes again, and the error stays to say why. `false`
/// (nothing written) when that subscription has since been replaced or
/// removed.
#[codeg_macros::boxed_async]
pub async fn record_push_error(
    conn: &DatabaseConnection,
    device_id: i32,
    created_at: DateTime<Utc>,
    error: &str,
    expired: bool,
) -> Result<bool, DbError> {
    let now = Utc::now();
    let result = relay_push_subscription::Entity::update_many()
        .set(relay_push_subscription::ActiveModel {
            last_error: Set(Some(error.to_string())),
            last_error_at: Set(Some(now)),
            expired_at: if expired { Set(Some(now)) } else { NotSet },
            ..Default::default()
        })
        .filter(same_push_subscription(device_id, created_at))
        .exec(conn)
        .await?;
    Ok(result.rows_affected > 0)
}

/// The devices with a subscription pushes go to (not expired), ascending.
#[codeg_macros::boxed_async]
pub async fn push_device_ids(conn: &DatabaseConnection) -> Result<Vec<i32>, DbError> {
    Ok(relay_push_subscription::Entity::find()
        .select_only()
        .column(relay_push_subscription::Column::DeviceId)
        .filter(relay_push_subscription::Column::ExpiredAt.is_null())
        .order_by_asc(relay_push_subscription::Column::DeviceId)
        .into_tuple::<i32>()
        .all(conn)
        .await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;

    #[tokio::test]
    async fn a_group_lists_its_members_only() {
        let db = fresh_in_memory_db().await;
        let a = insert_relay_device(
            &db.conn,
            NewRelayDevice {
                device_group: Some("g1".into()),
                ..device(1)
            },
        )
        .await
        .unwrap();
        let b = insert_relay_device(&db.conn, device(2)).await.unwrap();
        assert_eq!(a.device_group.as_deref(), Some("g1"));
        assert!(set_relay_device_group(&db.conn, b.id, "g1").await.unwrap());
        assert!(!set_relay_device_group(&db.conn, 999, "g1").await.unwrap());
        let ids: Vec<i32> = relay_devices_in_group(&db.conn, "g1")
            .await
            .unwrap()
            .into_iter()
            .map(|d| d.id)
            .collect();
        assert_eq!(ids, vec![a.id, b.id]);
    }

    async fn direct_in(db: &DatabaseConnection, group: &str) -> i32 {
        use crate::db::service::direct_device_service::{insert_direct_device, NewDirectDevice};
        insert_direct_device(
            db,
            NewDirectDevice {
                name: "Phone".into(),
                user_agent: "CodegMobile/0.1".into(),
                token_hash: format!("hash-{group}"),
                device_group: Some(group.into()),
            },
        )
        .await
        .unwrap()
        .id
    }

    #[tokio::test]
    async fn a_device_joins_a_group_only_while_it_has_a_member() {
        let db = fresh_in_memory_db().await;
        let in_group = |n| NewRelayDevice {
            device_group: Some("g1".into()),
            ..device(n)
        };
        // Nobody in it: not stored.
        assert_eq!(
            insert_relay_device_into_live_group(&db.conn, in_group(1))
                .await
                .unwrap(),
            None
        );
        assert!(relay_devices_in_group(&db.conn, "g1")
            .await
            .unwrap()
            .is_empty());

        // Its phone's direct device is there: stored.
        let direct = direct_in(&db.conn, "g1").await;
        let row = insert_relay_device_into_live_group(&db.conn, in_group(2))
            .await
            .unwrap()
            .expect("stored");
        assert_eq!(row.device_group.as_deref(), Some("g1"));

        // The group revoked (from another connection of the same database
        // all the same): every row of it goes, and the next one is refused.
        let removed = delete_device_group(&db.conn, "g1").await.unwrap();
        assert_eq!(
            removed,
            RemovedGroup {
                direct: vec![direct],
                relay: vec![row.id],
            }
        );
        assert_eq!(
            insert_relay_device_into_live_group(&db.conn, in_group(3))
                .await
                .unwrap(),
            None
        );
        assert!(list_relay_devices(&db.conn).await.unwrap().is_empty());
    }

    fn device(n: u8) -> NewRelayDevice {
        NewRelayDevice {
            name: format!("Phone {n}"),
            user_agent: "Mozilla/5.0 (iPhone)".into(),
            noise_pk: format!("pk-{n}"),
            tag: format!("tag-{n}"),
            token_hash: format!("hash-{n}"),
            device_group: None,
        }
    }

    #[tokio::test]
    async fn switches_are_off_until_turned_on() {
        let db = fresh_in_memory_db().await;
        assert!(!get_relay_srn_enabled(&db.conn).await.unwrap());

        set_relay_srn_enabled(&db.conn, true).await.unwrap();
        assert!(get_relay_srn_enabled(&db.conn).await.unwrap());

        set_relay_srn_enabled(&db.conn, false).await.unwrap();
        assert!(!get_relay_srn_enabled(&db.conn).await.unwrap());
        assert_eq!(
            app_metadata_service::get_value(&db.conn, RELAY_SRN_ENABLED_KEY)
                .await
                .unwrap()
                .as_deref(),
            Some("false")
        );

        assert!(!get_relay_srn_account_auto_approve(&db.conn).await.unwrap());
        set_relay_srn_account_auto_approve(&db.conn, true)
            .await
            .unwrap();
        assert!(get_relay_srn_account_auto_approve(&db.conn).await.unwrap());
        set_relay_srn_account_auto_approve(&db.conn, false)
            .await
            .unwrap();
        assert!(!get_relay_srn_account_auto_approve(&db.conn).await.unwrap());
    }

    #[tokio::test]
    async fn relays_follow_the_proxy_settings_until_told_not_to() {
        let db = fresh_in_memory_db().await;
        assert!(get_relay_use_proxy(&db.conn).await.unwrap());
        set_relay_use_proxy(&db.conn, false).await.unwrap();
        assert!(!get_relay_use_proxy(&db.conn).await.unwrap());
        set_relay_use_proxy(&db.conn, true).await.unwrap();
        assert!(get_relay_use_proxy(&db.conn).await.unwrap());
    }

    #[tokio::test]
    async fn endpoints_are_added_enabled_at_the_end_of_the_list() {
        let db = fresh_in_memory_db().await;
        let first = insert_relay_endpoint(&db.conn, " Home ", "https://relay.example.com")
            .await
            .unwrap();
        let second = insert_relay_endpoint(&db.conn, "Office", "https://relay.example.org")
            .await
            .unwrap();
        assert_eq!(first.name, "Home");
        assert_eq!(first.url, "https://relay.example.com");
        assert!(first.enabled);
        assert_eq!((first.position, second.position), (0, 1));

        let listed = list_relay_endpoints(&db.conn).await.unwrap();
        assert_eq!(
            listed.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![first.id, second.id]
        );
        assert_eq!(
            get_relay_endpoint(&db.conn, second.id).await.unwrap(),
            Some(second)
        );
    }

    #[tokio::test]
    async fn endpoints_refuse_a_blank_name_and_a_relay_already_added() {
        let db = fresh_in_memory_db().await;
        let err = insert_relay_endpoint(&db.conn, "  ", "https://relay.example.com")
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::Validation(_)), "{err:?}");
        let err = insert_relay_endpoint(&db.conn, "Home", " ")
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::Validation(_)), "{err:?}");

        insert_relay_endpoint(&db.conn, "Home", "https://relay.example.com")
            .await
            .unwrap();
        let err = insert_relay_endpoint(&db.conn, "Again", "https://relay.example.com")
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::Conflict(_)), "{err:?}");
        // one written by another request after the check: the index refuses it
        let raced = relay_endpoint::ActiveModel {
            id: NotSet,
            name: Set("Raced".into()),
            url: Set("https://relay.example.com".into()),
            enabled: Set(true),
            position: Set(1),
            created_at: Set(Utc::now()),
        }
        .insert(&db.conn)
        .await
        .unwrap_err();
        let err = conflict_or(raced, "relay is already added");
        assert!(matches!(err, DbError::Conflict(_)), "{err:?}");
        assert_eq!(list_relay_endpoints(&db.conn).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn endpoints_update_only_what_is_given_and_delete() {
        let db = fresh_in_memory_db().await;
        let row = insert_relay_endpoint(&db.conn, "Home", "https://relay.example.com")
            .await
            .unwrap();

        let unchanged = update_relay_endpoint(&db.conn, row.id, None, None)
            .await
            .unwrap();
        assert_eq!(unchanged, row);

        let off = update_relay_endpoint(&db.conn, row.id, None, Some(false))
            .await
            .unwrap();
        assert!(!off.enabled);
        assert_eq!(off.name, "Home");

        let renamed = update_relay_endpoint(&db.conn, row.id, Some(" Lab ".into()), None)
            .await
            .unwrap();
        assert_eq!(renamed.name, "Lab");
        assert!(!renamed.enabled);
        assert_eq!(renamed.url, row.url);
        assert_eq!(renamed.position, row.position);

        let err = update_relay_endpoint(&db.conn, row.id, Some(String::new()), None)
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::Validation(_)), "{err:?}");
        let err = update_relay_endpoint(&db.conn, row.id + 100, None, Some(true))
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::NotFound(_)), "{err:?}");

        delete_relay_endpoint(&db.conn, row.id).await.unwrap();
        delete_relay_endpoint(&db.conn, row.id).await.unwrap();
        assert!(list_relay_endpoints(&db.conn).await.unwrap().is_empty());
        assert_eq!(get_relay_endpoint(&db.conn, row.id).await.unwrap(), None);
    }

    #[tokio::test]
    async fn devices_are_found_by_noise_key_and_by_tag() {
        let db = fresh_in_memory_db().await;
        let first = insert_relay_device(&db.conn, device(1)).await.unwrap();
        let second = insert_relay_device(&db.conn, device(2)).await.unwrap();
        assert_eq!(first.name, "Phone 1");
        assert_eq!(first.token_hash, "hash-1");
        assert_eq!(first.last_seen_at, None);
        assert_eq!(first.last_relay_id, None);

        assert_eq!(
            list_relay_devices(&db.conn)
                .await
                .unwrap()
                .iter()
                .map(|d| d.id)
                .collect::<Vec<_>>(),
            vec![first.id, second.id]
        );
        assert_eq!(
            find_relay_device_by_noise_pk(&db.conn, "pk-2")
                .await
                .unwrap(),
            Some(second.clone())
        );
        assert_eq!(
            find_relay_device_by_tag(&db.conn, "tag-1").await.unwrap(),
            Some(first)
        );
        assert_eq!(
            get_relay_device(&db.conn, second.id).await.unwrap(),
            Some(second)
        );
        assert_eq!(
            find_relay_device_by_noise_pk(&db.conn, "tag-1")
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            find_relay_device_by_tag(&db.conn, "pk-1").await.unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn devices_refuse_a_noise_key_or_tag_already_paired() {
        let db = fresh_in_memory_db().await;
        insert_relay_device(&db.conn, device(1)).await.unwrap();

        let same_key = NewRelayDevice {
            tag: "tag-other".into(),
            ..device(1)
        };
        let err = insert_relay_device(&db.conn, same_key).await.unwrap_err();
        assert!(matches!(err, DbError::Conflict(_)), "{err:?}");

        let same_tag = NewRelayDevice {
            noise_pk: "pk-other".into(),
            ..device(1)
        };
        let err = insert_relay_device(&db.conn, same_tag).await.unwrap_err();
        assert!(matches!(err, DbError::Conflict(_)), "{err:?}");

        assert_eq!(list_relay_devices(&db.conn).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn devices_are_renamed_touched_and_deleted() {
        let db = fresh_in_memory_db().await;
        let row = insert_relay_device(&db.conn, device(1)).await.unwrap();

        let renamed = rename_relay_device(&db.conn, row.id, " Work phone ")
            .await
            .unwrap();
        assert_eq!(renamed.name, "Work phone");
        assert_eq!(renamed.tag, row.tag);
        let err = rename_relay_device(&db.conn, row.id, " ")
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::Validation(_)), "{err:?}");
        let err = rename_relay_device(&db.conn, row.id + 100, "Other")
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::NotFound(_)), "{err:?}");

        let before = Utc::now();
        assert!(touch_relay_device(&db.conn, row.id, "own-3").await.unwrap());
        let touched = get_relay_device(&db.conn, row.id).await.unwrap().unwrap();
        assert_eq!(touched.last_relay_id.as_deref(), Some("own-3"));
        let seen = touched.last_seen_at.expect("seen");
        assert!(seen >= before - chrono::Duration::seconds(1), "{seen}");
        assert_eq!(touched.name, "Work phone");
        assert_eq!(touched.created_at, row.created_at);

        assert!(touch_relay_device(&db.conn, row.id, "srn").await.unwrap());
        let touched = get_relay_device(&db.conn, row.id).await.unwrap().unwrap();
        assert_eq!(touched.last_relay_id.as_deref(), Some("srn"));

        delete_relay_device(&db.conn, row.id).await.unwrap();
        // Gone: touching writes nothing and says so; deleting again does not
        // fail.
        assert!(!touch_relay_device(&db.conn, row.id, "srn").await.unwrap());
        delete_relay_device(&db.conn, row.id).await.unwrap();
        assert!(list_relay_devices(&db.conn).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_region_and_the_region_cache_are_kept() {
        let db = fresh_in_memory_db().await;
        assert_eq!(get_relay_srn_region(&db.conn).await.unwrap(), None);
        assert_eq!(get_relay_srn_regions_cache(&db.conn).await.unwrap(), None);

        set_relay_srn_region(&db.conn, Some(" cn ")).await.unwrap();
        assert_eq!(
            get_relay_srn_region(&db.conn).await.unwrap().as_deref(),
            Some("cn")
        );
        set_relay_srn_region(&db.conn, Some("jp")).await.unwrap();
        assert_eq!(
            get_relay_srn_region(&db.conn).await.unwrap().as_deref(),
            Some("jp")
        );
        set_relay_srn_region(&db.conn, Some("  ")).await.unwrap();
        assert_eq!(get_relay_srn_region(&db.conn).await.unwrap(), None);
        set_relay_srn_region(&db.conn, Some("jp")).await.unwrap();
        set_relay_srn_region(&db.conn, None).await.unwrap();
        assert_eq!(get_relay_srn_region(&db.conn).await.unwrap(), None);

        set_relay_srn_regions_cache(&db.conn, r#"{"v":1,"rev":3}"#)
            .await
            .unwrap();
        set_relay_srn_regions_cache(&db.conn, r#"{"v":1,"rev":4}"#)
            .await
            .unwrap();
        assert_eq!(
            get_relay_srn_regions_cache(&db.conn)
                .await
                .unwrap()
                .as_deref(),
            Some(r#"{"v":1,"rev":4}"#)
        );
    }

    /// Writes a device's counter and when it was last seen (`None`: never),
    /// as hours of inactivity and real time would have.
    async fn set_activity(
        conn: &DatabaseConnection,
        id: i32,
        inactive_hours: i32,
        seen_hours_ago: Option<i64>,
    ) {
        relay_device::Entity::update_many()
            .set(relay_device::ActiveModel {
                inactive_hours: Set(inactive_hours),
                last_seen_at: Set(seen_hours_ago.map(|h| Utc::now() - Duration::hours(h))),
                ..Default::default()
            })
            .filter(relay_device::Column::Id.eq(id))
            .exec(conn)
            .await
            .unwrap();
    }

    async fn inactive_hours(conn: &DatabaseConnection, id: i32) -> (i32, i64) {
        let row = get_relay_device(conn, id).await.unwrap().unwrap();
        (row.inactive_hours, row.counted_hour)
    }

    #[tokio::test]
    async fn only_devices_away_for_an_hour_are_counted_once_per_hour() {
        let db = fresh_in_memory_db().await;
        let never = insert_relay_device(&db.conn, device(1)).await.unwrap();
        let connected = insert_relay_device(&db.conn, device(2)).await.unwrap();
        let away = insert_relay_device(&db.conn, device(3)).await.unwrap();
        assert_eq!(inactive_hours(&db.conn, never.id).await, (0, 0));
        assert!(touch_relay_device(&db.conn, connected.id, "srn")
            .await
            .unwrap());
        set_activity(&db.conn, away.id, 0, Some(2)).await;

        assert_eq!(
            count_inactive_relay_devices(&db.conn, 500_000)
                .await
                .unwrap(),
            2
        );
        assert_eq!(inactive_hours(&db.conn, never.id).await, (1, 500_000));
        assert_eq!(inactive_hours(&db.conn, away.id).await, (1, 500_000));
        assert_eq!(inactive_hours(&db.conn, connected.id).await, (0, 0));

        // A second scan in the same hour (another runtime's) counts nothing,
        // nor does one for an hour already past.
        assert_eq!(
            count_inactive_relay_devices(&db.conn, 500_000)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            count_inactive_relay_devices(&db.conn, 499_999)
                .await
                .unwrap(),
            0
        );
        assert_eq!(inactive_hours(&db.conn, never.id).await, (1, 500_000));

        // Hours not scanned (the computer was off or asleep) are not made up:
        // the next scan adds one.
        assert_eq!(
            count_inactive_relay_devices(&db.conn, 500_100)
                .await
                .unwrap(),
            2
        );
        assert_eq!(inactive_hours(&db.conn, never.id).await, (2, 500_100));
        assert_eq!(inactive_hours(&db.conn, connected.id).await, (0, 0));
    }

    #[tokio::test]
    async fn a_connection_zeroes_the_counter() {
        let db = fresh_in_memory_db().await;
        let one = insert_relay_device(&db.conn, device(1)).await.unwrap();
        let two = insert_relay_device(&db.conn, device(2)).await.unwrap();
        set_activity(&db.conn, one.id, 40, Some(3)).await;
        set_activity(&db.conn, two.id, 41, None).await;

        assert!(touch_relay_device(&db.conn, one.id, "own-1").await.unwrap());
        assert_eq!(inactive_hours(&db.conn, one.id).await.0, 0);

        // The periodic touch of live tunnels does the same, and skips ids
        // that are gone.
        touch_relay_devices(&db.conn, &[two.id, two.id + 100])
            .await
            .unwrap();
        touch_relay_devices(&db.conn, &[]).await.unwrap();
        let row = get_relay_device(&db.conn, two.id).await.unwrap().unwrap();
        assert_eq!(row.inactive_hours, 0);
        assert!(row.last_seen_at.is_some());
        assert_eq!(row.last_relay_id, None);

        assert_eq!(
            count_inactive_relay_devices(&db.conn, 500_000)
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn stale_devices_are_removed_only_while_still_due() {
        let db = fresh_in_memory_db().await;
        let due = insert_relay_device(&db.conn, device(1)).await.unwrap();
        let almost = insert_relay_device(&db.conn, device(2)).await.unwrap();
        let back = insert_relay_device(&db.conn, device(3)).await.unwrap();
        set_activity(&db.conn, due.id, INACTIVE_LIMIT_HOURS, None).await;
        set_activity(&db.conn, almost.id, INACTIVE_LIMIT_HOURS - 1, Some(5)).await;
        // Seen within the hour: stays whatever the counter says.
        set_activity(&db.conn, back.id, INACTIVE_LIMIT_HOURS + 3, Some(0)).await;

        assert_eq!(
            stale_relay_device_ids(&db.conn).await.unwrap(),
            vec![due.id]
        );
        assert!(!delete_stale_relay_device(&db.conn, almost.id)
            .await
            .unwrap());
        assert!(!delete_stale_relay_device(&db.conn, back.id).await.unwrap());

        // Selected, then the device reconnects (another runtime's touch)
        // before the delete: the delete matches nothing and the device stays.
        assert!(touch_relay_device(&db.conn, due.id, "srn").await.unwrap());
        assert!(!delete_stale_relay_device(&db.conn, due.id).await.unwrap());
        assert!(get_relay_device(&db.conn, due.id).await.unwrap().is_some());

        set_activity(&db.conn, due.id, INACTIVE_LIMIT_HOURS, Some(2)).await;
        assert!(delete_stale_relay_device(&db.conn, due.id).await.unwrap());
        assert_eq!(get_relay_device(&db.conn, due.id).await.unwrap(), None);
        // Removed once: a second runtime's delete finds nothing, and the
        // device's reconnect is refused.
        assert!(!delete_stale_relay_device(&db.conn, due.id).await.unwrap());
        assert!(!touch_relay_device(&db.conn, due.id, "srn").await.unwrap());
        assert!(stale_relay_device_ids(&db.conn).await.unwrap().is_empty());
        assert_eq!(list_relay_devices(&db.conn).await.unwrap().len(), 2);
    }

    fn subscription(device_id: i32) -> NewPushSubscription {
        NewPushSubscription {
            device_id,
            endpoint: "https://fcm.googleapis.com/fcm/send/abc".into(),
            p256dh: "p256dh-key".into(),
            auth: "auth-secret".into(),
            events: vec!["turn_complete".into(), "error".into()],
            hide_content: false,
        }
    }

    #[tokio::test]
    async fn push_subscriptions_round_trip() {
        let db = fresh_in_memory_db().await;
        let phone = insert_relay_device(&db.conn, device(1)).await.unwrap();
        let tablet = insert_relay_device(&db.conn, device(2)).await.unwrap();
        assert_eq!(
            get_push_subscription(&db.conn, phone.id).await.unwrap(),
            None
        );
        assert!(push_device_ids(&db.conn).await.unwrap().is_empty());

        let sub = upsert_push_subscription(&db.conn, subscription(phone.id))
            .await
            .unwrap();
        assert_eq!(sub.device_id, phone.id);
        assert_eq!(sub.endpoint, "https://fcm.googleapis.com/fcm/send/abc");
        assert_eq!(sub.p256dh, "p256dh-key");
        assert_eq!(sub.auth, "auth-secret");
        assert_eq!(sub.events, r#"["turn_complete","error"]"#);
        assert!(!sub.hide_content);
        assert_eq!(
            (sub.last_ok_at, sub.last_error.clone(), sub.expired_at),
            (None, None, None)
        );
        assert_eq!(
            get_push_subscription(&db.conn, phone.id).await.unwrap(),
            Some(sub.clone())
        );
        assert_eq!(push_device_ids(&db.conn).await.unwrap(), vec![phone.id]);

        assert!(
            update_push_settings(&db.conn, phone.id, vec!["permission_request".into()], true)
                .await
                .unwrap()
        );
        assert!(!update_push_settings(&db.conn, tablet.id, Vec::new(), true)
            .await
            .unwrap());
        let changed = get_push_subscription(&db.conn, phone.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(changed.events, r#"["permission_request"]"#);
        assert!(changed.hide_content);
        assert_eq!(changed.endpoint, sub.endpoint);

        // A failure that is not the end of the subscription: still pushed to.
        assert!(
            record_push_error(&db.conn, phone.id, sub.created_at, "HTTP 503", false)
                .await
                .unwrap()
        );
        let failed = get_push_subscription(&db.conn, phone.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(failed.last_error.as_deref(), Some("HTTP 503"));
        assert!(failed.last_error_at.is_some());
        assert_eq!(failed.expired_at, None);
        assert_eq!(list_push_subscriptions(&db.conn).await.unwrap().len(), 1);

        assert!(record_push_ok(&db.conn, phone.id, sub.created_at)
            .await
            .unwrap());
        let ok = get_push_subscription(&db.conn, phone.id)
            .await
            .unwrap()
            .unwrap();
        assert!(ok.last_ok_at.is_some());
        assert_eq!((ok.last_error, ok.last_error_at), (None, None));

        // Gone at the push service: kept with its error, no longer pushed to.
        assert!(
            record_push_error(&db.conn, phone.id, sub.created_at, "HTTP 410", true)
                .await
                .unwrap()
        );
        let expired = get_push_subscription(&db.conn, phone.id)
            .await
            .unwrap()
            .unwrap();
        assert!(expired.expired_at.is_some());
        assert_eq!(expired.last_error.as_deref(), Some("HTTP 410"));
        assert!(list_push_subscriptions(&db.conn).await.unwrap().is_empty());
        assert!(push_device_ids(&db.conn).await.unwrap().is_empty());

        // Subscribing again replaces the row and starts it afresh.
        let renewed = upsert_push_subscription(
            &db.conn,
            NewPushSubscription {
                endpoint: "https://updates.push.services.mozilla.com/wpush/v2/x".into(),
                ..subscription(phone.id)
            },
        )
        .await
        .unwrap();
        assert_eq!(renewed.id, sub.id);
        assert_eq!(
            renewed.endpoint,
            "https://updates.push.services.mozilla.com/wpush/v2/x"
        );
        assert_eq!(renewed.events, r#"["turn_complete","error"]"#);
        assert_eq!(
            (renewed.last_ok_at, renewed.last_error, renewed.expired_at),
            (None, None, None)
        );
        upsert_push_subscription(&db.conn, subscription(tablet.id))
            .await
            .unwrap();
        assert_eq!(
            push_device_ids(&db.conn).await.unwrap(),
            vec![phone.id, tablet.id]
        );

        delete_push_subscription(&db.conn, phone.id).await.unwrap();
        delete_push_subscription(&db.conn, phone.id).await.unwrap();
        assert_eq!(
            get_push_subscription(&db.conn, phone.id).await.unwrap(),
            None
        );
        assert_eq!(push_device_ids(&db.conn).await.unwrap(), vec![tablet.id]);
    }

    #[tokio::test]
    async fn a_push_subscription_needs_its_device() {
        let db = fresh_in_memory_db().await;
        let err = upsert_push_subscription(&db.conn, subscription(42))
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::NotFound(_)), "{err:?}");
        assert!(list_push_subscriptions(&db.conn).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_late_push_result_leaves_a_replacement_alone() {
        let db = fresh_in_memory_db().await;
        let phone = insert_relay_device(&db.conn, device(1)).await.unwrap();
        let old = upsert_push_subscription(&db.conn, subscription(phone.id))
            .await
            .unwrap();
        assert!(
            push_subscription_is_current(&db.conn, phone.id, old.created_at)
                .await
                .unwrap()
        );

        // The device subscribes again while a push to the old one is out.
        let renewed = upsert_push_subscription(
            &db.conn,
            NewPushSubscription {
                endpoint: "https://updates.push.services.mozilla.com/wpush/v2/x".into(),
                ..subscription(phone.id)
            },
        )
        .await
        .unwrap();
        assert_ne!(renewed.created_at, old.created_at);
        assert!(
            !push_subscription_is_current(&db.conn, phone.id, old.created_at)
                .await
                .unwrap()
        );

        // The old endpoint's answers do not touch the new subscription.
        assert!(
            !record_push_error(&db.conn, phone.id, old.created_at, "HTTP 410", true)
                .await
                .unwrap()
        );
        assert!(!record_push_ok(&db.conn, phone.id, old.created_at)
            .await
            .unwrap());
        assert_eq!(
            get_push_subscription(&db.conn, phone.id).await.unwrap(),
            Some(renewed.clone())
        );
        assert_eq!(push_device_ids(&db.conn).await.unwrap(), vec![phone.id]);

        // An expired or removed subscription is no longer current.
        assert!(
            record_push_error(&db.conn, phone.id, renewed.created_at, "HTTP 410", true)
                .await
                .unwrap()
        );
        assert!(
            !push_subscription_is_current(&db.conn, phone.id, renewed.created_at)
                .await
                .unwrap()
        );
        delete_push_subscription(&db.conn, phone.id).await.unwrap();
        assert!(!record_push_ok(&db.conn, phone.id, renewed.created_at)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn removing_a_device_removes_its_push_subscription() {
        let db = fresh_in_memory_db().await;
        let removed = insert_relay_device(&db.conn, device(1)).await.unwrap();
        let cascaded = insert_relay_device(&db.conn, device(2)).await.unwrap();
        let stale = insert_relay_device(&db.conn, device(3)).await.unwrap();
        let kept = insert_relay_device(&db.conn, device(4)).await.unwrap();
        for id in [removed.id, cascaded.id, stale.id, kept.id] {
            upsert_push_subscription(&db.conn, subscription(id))
                .await
                .unwrap();
        }

        delete_relay_device(&db.conn, removed.id).await.unwrap();
        assert_eq!(
            get_push_subscription(&db.conn, removed.id).await.unwrap(),
            None
        );

        // The foreign key alone cascades too.
        relay_device::Entity::delete_by_id(cascaded.id)
            .exec(&db.conn)
            .await
            .unwrap();
        assert_eq!(
            get_push_subscription(&db.conn, cascaded.id).await.unwrap(),
            None
        );

        set_activity(&db.conn, stale.id, INACTIVE_LIMIT_HOURS, None).await;
        assert!(delete_stale_relay_device(&db.conn, stale.id).await.unwrap());
        assert_eq!(
            get_push_subscription(&db.conn, stale.id).await.unwrap(),
            None
        );

        assert_eq!(push_device_ids(&db.conn).await.unwrap(), vec![kept.id]);
    }
}
