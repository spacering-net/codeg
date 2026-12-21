//! The Codeg mobile app's push subscriptions (`native_push_subscription`),
//! sent through Codeg's push gateway. One per phone: a phone is the
//! subscribing device's device group (its relay and direct-access devices,
//! `web::device_groups`), or the device alone when it has none. Subscribing
//! replaces the phone's row, whichever of its devices made it, and the Web
//! Push subscriptions of the phone's relay devices: a phone gets each push
//! once. Devices joining one group become one phone, which keeps one row
//! the same way (`relay_service::join_device_group`). The keys are the
//! app's, not a credential to this computer.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ColumnTrait, Condition, ConnectionTrait,
    DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set, TransactionTrait,
};

use crate::db::entities::{
    direct_device, native_push_subscription, relay_device, relay_push_subscription,
};
use crate::db::error::DbError;
use crate::db::service::relay_service::events_json;

/// The device a request came from: through a relay tunnel, or with a
/// direct-access device token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PushDevice {
    Relay(i32),
    Direct(i32),
}

/// The devices of one phone, by kind.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Phone {
    pub relay: Vec<i32>,
    pub direct: Vec<i32>,
}

impl Phone {
    /// A device without a group: its phone is itself.
    fn lone(device: PushDevice) -> Self {
        match device {
            PushDevice::Relay(id) => Self {
                relay: vec![id],
                direct: Vec::new(),
            },
            PushDevice::Direct(id) => Self {
                relay: Vec::new(),
                direct: vec![id],
            },
        }
    }

    /// The phone's native subscription rows, whichever of its devices made
    /// them.
    fn subscriptions(&self) -> Condition {
        Condition::any()
            .add(native_push_subscription::Column::RelayDeviceId.is_in(self.relay.iter().copied()))
            .add(
                native_push_subscription::Column::DirectDeviceId.is_in(self.direct.iter().copied()),
            )
    }
}

/// The device that made `row`.
pub fn device_of(row: &native_push_subscription::Model) -> Option<PushDevice> {
    match (row.relay_device_id, row.direct_device_id) {
        (Some(id), None) => Some(PushDevice::Relay(id)),
        (None, Some(id)) => Some(PushDevice::Direct(id)),
        // The table's CHECK allows neither of the others.
        _ => None,
    }
}

/// Every device's group, read at once: what the push notifier needs to tell
/// each subscription's phone without a query per push.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PhoneBook {
    relay: HashMap<i32, Option<String>>,
    direct: HashMap<i32, Option<String>>,
}

impl PhoneBook {
    /// `device`'s phone; `None` when the device is gone.
    pub fn phone_of(&self, device: PushDevice) -> Option<Phone> {
        let group = match device {
            PushDevice::Relay(id) => self.relay.get(&id)?,
            PushDevice::Direct(id) => self.direct.get(&id)?,
        };
        let Some(group) = group else {
            return Some(Phone::lone(device));
        };
        let members = |devices: &HashMap<i32, Option<String>>| {
            let mut ids: Vec<i32> = devices
                .iter()
                .filter(|(_, other)| other.as_deref() == Some(group.as_str()))
                .map(|(id, _)| *id)
                .collect();
            ids.sort_unstable();
            ids
        };
        Some(Phone {
            relay: members(&self.relay),
            direct: members(&self.direct),
        })
    }

    #[cfg(any(test, feature = "test-utils"))]
    pub fn with(relay: &[(i32, Option<&str>)], direct: &[(i32, Option<&str>)]) -> Self {
        let own = |devices: &[(i32, Option<&str>)]| {
            devices
                .iter()
                .map(|(id, group)| (*id, group.map(str::to_string)))
                .collect()
        };
        Self {
            relay: own(relay),
            direct: own(direct),
        }
    }
}

/// Every device's group.
#[codeg_macros::boxed_async]
pub async fn phone_book(conn: &DatabaseConnection) -> Result<PhoneBook, DbError> {
    let relay: Vec<(i32, Option<String>)> = relay_device::Entity::find()
        .select_only()
        .column(relay_device::Column::Id)
        .column(relay_device::Column::DeviceGroup)
        .into_tuple()
        .all(conn)
        .await?;
    let direct: Vec<(i32, Option<String>)> = direct_device::Entity::find()
        .select_only()
        .column(direct_device::Column::Id)
        .column(direct_device::Column::DeviceGroup)
        .into_tuple()
        .all(conn)
        .await?;
    Ok(PhoneBook {
        relay: relay.into_iter().collect(),
        direct: direct.into_iter().collect(),
    })
}

async fn find_phone<C: ConnectionTrait>(
    conn: &C,
    device: PushDevice,
) -> Result<Option<Phone>, DbError> {
    let group = match device {
        PushDevice::Relay(id) => relay_device::Entity::find_by_id(id)
            .one(conn)
            .await?
            .map(|row| row.device_group),
        PushDevice::Direct(id) => direct_device::Entity::find_by_id(id)
            .one(conn)
            .await?
            .map(|row| row.device_group),
    };
    let Some(group) = group else {
        return Ok(None);
    };
    let Some(group) = group else {
        return Ok(Some(Phone::lone(device)));
    };
    Ok(Some(group_phone(conn, &group).await?))
}

/// The phone that is the device group `group`.
async fn group_phone<C: ConnectionTrait>(conn: &C, group: &str) -> Result<Phone, DbError> {
    let relay = relay_device::Entity::find()
        .select_only()
        .column(relay_device::Column::Id)
        .filter(relay_device::Column::DeviceGroup.eq(group))
        .order_by_asc(relay_device::Column::Id)
        .into_tuple()
        .all(conn)
        .await?;
    let direct = direct_device::Entity::find()
        .select_only()
        .column(direct_device::Column::Id)
        .filter(direct_device::Column::DeviceGroup.eq(group))
        .order_by_asc(direct_device::Column::Id)
        .into_tuple()
        .all(conn)
        .await?;
    Ok(Phone { relay, direct })
}

/// Devices just joined the group `group`: the phone it now is keeps one
/// native subscription, the most recently made of its devices' (the app's
/// latest), and with one no Web Push subscriptions, so the phone still gets
/// each push once. Run in the transaction that moved the devices.
pub(crate) async fn consolidate_group<C: ConnectionTrait>(
    conn: &C,
    group: &str,
) -> Result<(), DbError> {
    let phone = group_phone(conn, group).await?;
    let Some(kept) = native_push_subscription::Entity::find()
        .filter(phone.subscriptions())
        .order_by_desc(native_push_subscription::Column::CreatedAt)
        .order_by_desc(native_push_subscription::Column::Id)
        .one(conn)
        .await?
    else {
        return Ok(());
    };
    native_push_subscription::Entity::delete_many()
        .filter(phone.subscriptions())
        .filter(native_push_subscription::Column::Id.ne(kept.id))
        .exec(conn)
        .await?;
    relay_push_subscription::Entity::delete_many()
        .filter(relay_push_subscription::Column::DeviceId.is_in(phone.relay.iter().copied()))
        .exec(conn)
        .await?;
    Ok(())
}

/// `device`'s phone; `None` when the device is gone.
#[codeg_macros::boxed_async]
pub async fn phone_of(
    conn: &DatabaseConnection,
    device: PushDevice,
) -> Result<Option<Phone>, DbError> {
    find_phone(conn, device).await
}

async fn find_for_phone<C: ConnectionTrait>(
    conn: &C,
    phone: &Phone,
) -> Result<Option<native_push_subscription::Model>, DbError> {
    Ok(native_push_subscription::Entity::find()
        .filter(phone.subscriptions())
        .order_by_desc(native_push_subscription::Column::Id)
        .one(conn)
        .await?)
}

/// The phone's subscription, expired or not.
#[codeg_macros::boxed_async]
pub async fn subscription_of_phone(
    conn: &DatabaseConnection,
    phone: &Phone,
) -> Result<Option<native_push_subscription::Model>, DbError> {
    find_for_phone(conn, phone).await
}

/// A phone's subscription as its app sends it (already validated by the
/// caller).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewNativeSubscription {
    /// The device the request came from.
    pub device: PushDevice,
    pub platform: String,
    pub handle: String,
    /// Base64url of the app's P-256 public key for this computer.
    pub p256dh: String,
    /// Base64url of the app's auth secret for this computer.
    pub auth: String,
    /// The event names to push, for a phone subscribing afresh.
    pub events: Vec<String>,
    pub hide_content: bool,
}

/// Stores the phone's subscription: the row of whichever of its devices
/// had one goes, and so do the Web Push subscriptions of its relay devices.
/// The new row starts with no results and not expired; a phone that had a
/// row keeps the events and content setting it chose (the app subscribes
/// again whenever its token or handle changes). `NotFound` if the device is
/// gone; checked here rather than left to the foreign key, which a
/// connection may not enforce. Callers hold `web::device_groups::writing`.
#[codeg_macros::boxed_async]
pub async fn upsert_subscription(
    conn: &DatabaseConnection,
    sub: NewNativeSubscription,
) -> Result<native_push_subscription::Model, DbError> {
    let txn = conn.begin().await?;
    let Some(phone) = find_phone(&txn, sub.device).await? else {
        return Err(DbError::NotFound(format!("push device {:?}", sub.device)));
    };
    let (events, hide_content) = match find_for_phone(&txn, &phone).await? {
        Some(previous) => (previous.events, previous.hide_content),
        None => (events_json(&sub.events), sub.hide_content),
    };
    native_push_subscription::Entity::delete_many()
        .filter(phone.subscriptions())
        .exec(&txn)
        .await?;
    relay_push_subscription::Entity::delete_many()
        .filter(relay_push_subscription::Column::DeviceId.is_in(phone.relay.iter().copied()))
        .exec(&txn)
        .await?;
    let (relay_device_id, direct_device_id) = match sub.device {
        PushDevice::Relay(id) => (Some(id), None),
        PushDevice::Direct(id) => (None, Some(id)),
    };
    let row = native_push_subscription::ActiveModel {
        id: NotSet,
        relay_device_id: Set(relay_device_id),
        direct_device_id: Set(direct_device_id),
        platform: Set(sub.platform),
        handle: Set(sub.handle),
        p256dh: Set(sub.p256dh),
        auth: Set(sub.auth),
        events: Set(events),
        hide_content: Set(hide_content),
        created_at: Set(Utc::now()),
        last_ok_at: Set(None),
        last_error: Set(None),
        last_error_at: Set(None),
        expired_at: Set(None),
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
    Ok(row)
}

/// The subscription `id`, expired or not.
#[codeg_macros::boxed_async]
pub async fn get_subscription(
    conn: &DatabaseConnection,
    id: i32,
) -> Result<Option<native_push_subscription::Model>, DbError> {
    Ok(native_push_subscription::Entity::find_by_id(id)
        .one(conn)
        .await?)
}

/// Removes the subscription `id`; none is not an error.
#[codeg_macros::boxed_async]
pub async fn delete_subscription(conn: &DatabaseConnection, id: i32) -> Result<(), DbError> {
    native_push_subscription::Entity::delete_by_id(id)
        .exec(conn)
        .await?;
    Ok(())
}

/// Removes the subscriptions made by any of these devices: they are being
/// removed (the foreign key's cascade does it too, on a connection that
/// enforces it).
pub(crate) async fn delete_for_devices<C: ConnectionTrait>(
    conn: &C,
    relay: &[i32],
    direct: &[i32],
) -> Result<(), DbError> {
    if relay.is_empty() && direct.is_empty() {
        return Ok(());
    }
    let phone = Phone {
        relay: relay.to_vec(),
        direct: direct.to_vec(),
    };
    native_push_subscription::Entity::delete_many()
        .filter(phone.subscriptions())
        .exec(conn)
        .await?;
    Ok(())
}

/// Changes what the subscription `id` pushes. `false` when it is gone.
#[codeg_macros::boxed_async]
pub async fn update_settings(
    conn: &DatabaseConnection,
    id: i32,
    events: Vec<String>,
    hide_content: bool,
) -> Result<bool, DbError> {
    let result = native_push_subscription::Entity::update_many()
        .set(native_push_subscription::ActiveModel {
            events: Set(events_json(&events)),
            hide_content: Set(hide_content),
            ..Default::default()
        })
        .filter(native_push_subscription::Column::Id.eq(id))
        .exec(conn)
        .await?;
    Ok(result.rows_affected > 0)
}

/// The subscriptions pushes go to: every one the gateway has not declared
/// gone.
#[codeg_macros::boxed_async]
pub async fn list_subscriptions(
    conn: &DatabaseConnection,
) -> Result<Vec<native_push_subscription::Model>, DbError> {
    Ok(native_push_subscription::Entity::find()
        .filter(native_push_subscription::Column::ExpiredAt.is_null())
        .order_by_asc(native_push_subscription::Column::Id)
        .all(conn)
        .await?)
}

/// The subscription `id` as it was made at `created_at`: one replaced since
/// is another row, or the same id made at another time.
fn same_subscription(id: i32, created_at: DateTime<Utc>) -> Condition {
    Condition::all()
        .add(native_push_subscription::Column::Id.eq(id))
        .add(native_push_subscription::Column::CreatedAt.eq(created_at))
}

/// The gateway accepted a push to the subscription `id` made at
/// `created_at`: records when, and clears the last error. `false` (nothing
/// written) when that subscription has since been replaced or removed.
#[codeg_macros::boxed_async]
pub async fn record_ok(
    conn: &DatabaseConnection,
    id: i32,
    created_at: DateTime<Utc>,
) -> Result<bool, DbError> {
    let result = native_push_subscription::Entity::update_many()
        .set(native_push_subscription::ActiveModel {
            last_ok_at: Set(Some(Utc::now())),
            last_error: Set(None),
            last_error_at: Set(None),
            ..Default::default()
        })
        .filter(same_subscription(id, created_at))
        .exec(conn)
        .await?;
    Ok(result.rows_affected > 0)
}

/// A push to the subscription `id` made at `created_at` finally failed with
/// `error`. `expired` (the gateway's 410) also marks it gone. `false`
/// (nothing written) when that subscription has since been replaced or
/// removed.
#[codeg_macros::boxed_async]
pub async fn record_error(
    conn: &DatabaseConnection,
    id: i32,
    created_at: DateTime<Utc>,
    error: &str,
    expired: bool,
) -> Result<bool, DbError> {
    let now = Utc::now();
    let result = native_push_subscription::Entity::update_many()
        .set(native_push_subscription::ActiveModel {
            last_error: Set(Some(error.to_string())),
            last_error_at: Set(Some(now)),
            expired_at: if expired { Set(Some(now)) } else { NotSet },
            ..Default::default()
        })
        .filter(same_subscription(id, created_at))
        .exec(conn)
        .await?;
    Ok(result.rows_affected > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::service::direct_device_service::{self, NewDirectDevice};
    use crate::db::service::relay_service::{self, NewPushSubscription, NewRelayDevice};
    use crate::db::test_helpers::fresh_in_memory_db;

    const P256DH: &str =
        "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";

    async fn relay(conn: &DatabaseConnection, n: u8, group: Option<&str>) -> i32 {
        relay_service::insert_relay_device(
            conn,
            NewRelayDevice {
                name: format!("Phone {n}"),
                user_agent: "CodegMobile/0.1".into(),
                noise_pk: format!("pk-{n}"),
                tag: format!("tag-{n}"),
                token_hash: format!("hash-{n}"),
                device_group: group.map(str::to_string),
            },
        )
        .await
        .unwrap()
        .id
    }

    async fn direct(conn: &DatabaseConnection, n: u8, group: Option<&str>) -> i32 {
        direct_device_service::insert_direct_device(
            conn,
            NewDirectDevice {
                name: format!("Phone {n}"),
                user_agent: "CodegMobile/0.1".into(),
                token_hash: format!("direct-hash-{n}"),
                device_group: group.map(str::to_string),
            },
        )
        .await
        .unwrap()
        .id
    }

    fn native(device: PushDevice, handle: &str) -> NewNativeSubscription {
        NewNativeSubscription {
            device,
            platform: "apns".into(),
            handle: handle.into(),
            p256dh: P256DH.into(),
            auth: "BTBZMqHH6r4Tts7J_aSIgg".into(),
            events: vec!["turn_complete".into(), "error".into()],
            hide_content: false,
        }
    }

    async fn web(conn: &DatabaseConnection, device_id: i32) {
        relay_service::upsert_push_subscription(
            conn,
            NewPushSubscription {
                device_id,
                endpoint: "https://fcm.googleapis.com/fcm/send/x".into(),
                p256dh: P256DH.into(),
                auth: "BTBZMqHH6r4Tts7J_aSIgg".into(),
                events: vec!["error".into()],
                hide_content: false,
            },
        )
        .await
        .unwrap();
    }

    async fn all(conn: &DatabaseConnection) -> Vec<native_push_subscription::Model> {
        native_push_subscription::Entity::find()
            .order_by_asc(native_push_subscription::Column::Id)
            .all(conn)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_phone_is_its_group_or_the_device_alone() {
        let db = fresh_in_memory_db().await;
        let conn = &db.conn;
        let grouped_relay = relay(conn, 1, Some("g")).await;
        let grouped_direct = direct(conn, 1, Some("g")).await;
        let lone_relay = relay(conn, 2, None).await;
        let lone_direct = direct(conn, 2, None).await;
        let other = relay(conn, 3, Some("other")).await;

        let phone = Phone {
            relay: vec![grouped_relay],
            direct: vec![grouped_direct],
        };
        assert_eq!(
            phone_of(conn, PushDevice::Relay(grouped_relay))
                .await
                .unwrap(),
            Some(phone.clone())
        );
        assert_eq!(
            phone_of(conn, PushDevice::Direct(grouped_direct))
                .await
                .unwrap(),
            Some(phone.clone())
        );
        assert_eq!(
            phone_of(conn, PushDevice::Relay(lone_relay)).await.unwrap(),
            Some(Phone {
                relay: vec![lone_relay],
                direct: vec![],
            })
        );
        assert_eq!(
            phone_of(conn, PushDevice::Direct(lone_direct))
                .await
                .unwrap(),
            Some(Phone {
                relay: vec![],
                direct: vec![lone_direct],
            })
        );
        assert_eq!(phone_of(conn, PushDevice::Direct(999)).await.unwrap(), None);

        // The book read at once says the same.
        let book = phone_book(conn).await.unwrap();
        assert_eq!(
            book.phone_of(PushDevice::Direct(grouped_direct)),
            Some(phone)
        );
        assert_eq!(
            book.phone_of(PushDevice::Relay(other)),
            Some(Phone {
                relay: vec![other],
                direct: vec![],
            })
        );
        assert_eq!(
            book.phone_of(PushDevice::Direct(lone_direct)),
            Some(Phone {
                relay: vec![],
                direct: vec![lone_direct],
            })
        );
        assert_eq!(book.phone_of(PushDevice::Relay(999)), None);
    }

    #[tokio::test]
    async fn a_phone_keeps_one_row_and_its_settings() {
        let db = fresh_in_memory_db().await;
        let conn = &db.conn;
        let r = relay(conn, 1, Some("g")).await;
        let d = direct(conn, 1, Some("g")).await;
        let stranger = direct(conn, 2, None).await;

        let first = upsert_subscription(conn, native(PushDevice::Relay(r), "h1.first"))
            .await
            .unwrap();
        assert_eq!(
            (first.relay_device_id, first.direct_device_id),
            (Some(r), None)
        );
        assert_eq!(first.events, r#"["turn_complete","error"]"#);
        update_settings(conn, first.id, vec!["question_request".into()], true)
            .await
            .unwrap();
        record_error(conn, first.id, first.created_at, "HTTP 410 Gone", true)
            .await
            .unwrap();
        upsert_subscription(conn, native(PushDevice::Direct(stranger), "h1.stranger"))
            .await
            .unwrap();

        // The same phone through its other device: one row, the new one,
        // with the settings it chose and nothing of the old results.
        let second = upsert_subscription(conn, native(PushDevice::Direct(d), "h1.second"))
            .await
            .unwrap();
        assert_eq!(
            (second.relay_device_id, second.direct_device_id),
            (None, Some(d))
        );
        assert_eq!(second.handle, "h1.second");
        assert_eq!(second.events, r#"["question_request"]"#);
        assert!(second.hide_content);
        assert_eq!((second.expired_at, second.last_error), (None, None));
        let rows = all(conn).await;
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .any(|row| row.direct_device_id == Some(stranger)));
        let phone = phone_of(conn, PushDevice::Relay(r)).await.unwrap().unwrap();
        assert_eq!(
            subscription_of_phone(conn, &phone)
                .await
                .unwrap()
                .map(|row| row.id),
            Some(second.id)
        );
    }

    #[tokio::test]
    async fn a_native_subscription_replaces_the_phones_web_push() {
        let db = fresh_in_memory_db().await;
        let conn = &db.conn;
        let r = relay(conn, 1, Some("g")).await;
        let d = direct(conn, 1, Some("g")).await;
        let other = relay(conn, 2, None).await;
        web(conn, r).await;
        web(conn, other).await;

        upsert_subscription(conn, native(PushDevice::Direct(d), "h1.x"))
            .await
            .unwrap();
        assert_eq!(
            relay_service::get_push_subscription(conn, r).await.unwrap(),
            None
        );
        // Another phone's Web Push stays.
        assert!(relay_service::get_push_subscription(conn, other)
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn merging_two_phones_keeps_their_latest_native_subscription() {
        let db = fresh_in_memory_db().await;
        let conn = &db.conn;
        // Each half of the phone subscribed as a phone of its own.
        let r = relay(conn, 1, None).await;
        let d = direct(conn, 1, Some("gd")).await;
        let sibling = direct(conn, 2, Some("gd")).await;
        let other = direct(conn, 3, None).await;
        upsert_subscription(conn, native(PushDevice::Relay(r), "h1.old"))
            .await
            .unwrap();
        upsert_subscription(conn, native(PushDevice::Direct(d), "h1.new"))
            .await
            .unwrap();
        upsert_subscription(conn, native(PushDevice::Direct(other), "h1.other"))
            .await
            .unwrap();

        relay_service::join_device_group(conn, &[r], &[], "gd")
            .await
            .unwrap();
        let handles: Vec<String> = all(conn).await.into_iter().map(|row| row.handle).collect();
        // Another phone's subscription stays.
        assert_eq!(handles, ["h1.new", "h1.other"]);
        let phone = phone_of(conn, PushDevice::Direct(sibling))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            subscription_of_phone(conn, &phone)
                .await
                .unwrap()
                .map(|row| row.handle)
                .as_deref(),
            Some("h1.new")
        );
    }

    #[tokio::test]
    async fn merging_a_native_phone_drops_the_other_halfs_web_push() {
        let db = fresh_in_memory_db().await;
        let conn = &db.conn;
        let r = relay(conn, 1, Some("gr")).await;
        let d = direct(conn, 1, None).await;
        let other = relay(conn, 2, None).await;
        web(conn, r).await;
        web(conn, other).await;
        upsert_subscription(conn, native(PushDevice::Direct(d), "h1.x"))
            .await
            .unwrap();

        relay_service::join_device_group(conn, &[], &[d], "gr")
            .await
            .unwrap();
        assert_eq!(
            relay_service::get_push_subscription(conn, r).await.unwrap(),
            None
        );
        assert_eq!(
            all(conn)
                .await
                .into_iter()
                .map(|row| row.handle)
                .collect::<Vec<_>>(),
            ["h1.x"]
        );
        // Another phone's Web Push stays.
        assert!(relay_service::get_push_subscription(conn, other)
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn merging_phones_without_native_push_keeps_their_web_push() {
        let db = fresh_in_memory_db().await;
        let conn = &db.conn;
        let r = relay(conn, 1, None).await;
        let d = direct(conn, 1, None).await;
        web(conn, r).await;

        relay_service::join_device_group(conn, &[r], &[d], "g")
            .await
            .unwrap();
        assert!(relay_service::get_push_subscription(conn, r)
            .await
            .unwrap()
            .is_some());
        assert_eq!(
            direct_device_service::get_direct_device(conn, d)
                .await
                .unwrap()
                .unwrap()
                .device_group
                .as_deref(),
            Some("g")
        );
    }

    #[tokio::test]
    async fn a_subscription_needs_its_device() {
        let db = fresh_in_memory_db().await;
        let err = upsert_subscription(&db.conn, native(PushDevice::Direct(7), "h1.x"))
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::NotFound(_)), "{err:?}");
    }

    #[tokio::test]
    async fn results_go_to_the_subscription_they_were_for() {
        let db = fresh_in_memory_db().await;
        let conn = &db.conn;
        let d = direct(conn, 1, None).await;
        let old = upsert_subscription(conn, native(PushDevice::Direct(d), "h1.old"))
            .await
            .unwrap();
        assert!(record_ok(conn, old.id, old.created_at).await.unwrap());
        let row = get_subscription(conn, old.id).await.unwrap().unwrap();
        assert!(row.last_ok_at.is_some());

        let new = upsert_subscription(conn, native(PushDevice::Direct(d), "h1.new"))
            .await
            .unwrap();
        assert!(!record_error(conn, old.id, old.created_at, "late", true)
            .await
            .unwrap());
        assert_eq!(list_subscriptions(conn).await.unwrap(), vec![new.clone()]);
        assert!(
            record_error(conn, new.id, new.created_at, "HTTP 410 Gone", true)
                .await
                .unwrap()
        );
        assert!(list_subscriptions(conn).await.unwrap().is_empty());
        let row = get_subscription(conn, new.id).await.unwrap().unwrap();
        assert!(row.expired_at.is_some());
        assert_eq!(row.last_error.as_deref(), Some("HTTP 410 Gone"));

        delete_subscription(conn, new.id).await.unwrap();
        assert!(all(conn).await.is_empty());
    }

    #[tokio::test]
    async fn removing_devices_removes_their_subscriptions() {
        let db = fresh_in_memory_db().await;
        let conn = &db.conn;
        // Without foreign keys, so the services' own deletes are what is
        // tested.
        conn.execute_unprepared("PRAGMA foreign_keys=OFF;")
            .await
            .unwrap();
        let lone_relay = relay(conn, 1, None).await;
        let lone_direct = direct(conn, 1, None).await;
        let stale_direct = direct(conn, 2, None).await;
        let grouped = direct(conn, 3, Some("g")).await;
        relay(conn, 3, Some("g")).await;
        for device in [
            PushDevice::Relay(lone_relay),
            PushDevice::Direct(lone_direct),
            PushDevice::Direct(stale_direct),
            PushDevice::Direct(grouped),
        ] {
            upsert_subscription(conn, native(device, "h1.x"))
                .await
                .unwrap();
        }
        let left = |rows: Vec<native_push_subscription::Model>| {
            rows.into_iter()
                .filter_map(|row| device_of(&row))
                .collect::<Vec<_>>()
        };

        relay_service::delete_relay_device(conn, lone_relay)
            .await
            .unwrap();
        direct_device_service::delete_direct_device(conn, lone_direct)
            .await
            .unwrap();
        relay_service::delete_device_group(conn, "g").await.unwrap();
        assert_eq!(
            left(all(conn).await),
            vec![PushDevice::Direct(stale_direct)]
        );

        direct_device_service::delete_all_direct_devices(conn)
            .await
            .unwrap();
        assert!(all(conn).await.is_empty());
    }
}
