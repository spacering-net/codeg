//! What relay access keeps in the database: the self-hosted relays
//! (`relay_endpoint`), the devices paired through a relay (`relay_device`)
//! and the two switches in `app_metadata` (`relay_enabled`,
//! `relay_srn_enabled`). Keys and tokens never come here in the clear: a
//! relay's access key lives in the system keyring, a device's reconnect
//! token arrives already hashed.

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ColumnTrait, DatabaseConnection, DbErr, EntityTrait,
    IntoActiveModel, QueryFilter, QueryOrder, Set,
};

use crate::db::entities::{relay_device, relay_endpoint};
use crate::db::error::DbError;
use crate::db::service::app_metadata_service;

/// `app_metadata` key of the master switch "Access through a relay".
pub const RELAY_ENABLED_KEY: &str = "relay_enabled";
/// `app_metadata` key of the SpaceRing-hosted relay's switch.
pub const RELAY_SRN_ENABLED_KEY: &str = "relay_srn_enabled";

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

/// Whether relay access as a whole is on. Off until the user turns it on.
#[codeg_macros::boxed_async]
pub async fn get_relay_enabled(conn: &DatabaseConnection) -> Result<bool, DbError> {
    get_switch(conn, RELAY_ENABLED_KEY).await
}

#[codeg_macros::boxed_async]
pub async fn set_relay_enabled(conn: &DatabaseConnection, enabled: bool) -> Result<(), DbError> {
    set_switch(conn, RELAY_ENABLED_KEY, enabled).await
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
    }
    .insert(conn)
    .await
    .map_err(|e| conflict_or(e, "the device is already paired"))?;
    Ok(model)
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

/// Removes a device; one that is not there is not an error.
#[codeg_macros::boxed_async]
pub async fn delete_relay_device(conn: &DatabaseConnection, id: i32) -> Result<(), DbError> {
    relay_device::Entity::delete_by_id(id).exec(conn).await?;
    Ok(())
}

/// Records that a connection of the device was just accepted through
/// `relay_id` (`srn`, `own-<id>`). A device removed meanwhile is left
/// removed: nothing is written and it is not an error.
#[codeg_macros::boxed_async]
pub async fn touch_relay_device(
    conn: &DatabaseConnection,
    id: i32,
    relay_id: &str,
) -> Result<(), DbError> {
    relay_device::Entity::update_many()
        .set(relay_device::ActiveModel {
            last_seen_at: Set(Some(Utc::now())),
            last_relay_id: Set(Some(relay_id.to_string())),
            ..Default::default()
        })
        .filter(relay_device::Column::Id.eq(id))
        .exec(conn)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;

    fn device(n: u8) -> NewRelayDevice {
        NewRelayDevice {
            name: format!("Phone {n}"),
            user_agent: "Mozilla/5.0 (iPhone)".into(),
            noise_pk: format!("pk-{n}"),
            tag: format!("tag-{n}"),
            token_hash: format!("hash-{n}"),
        }
    }

    #[tokio::test]
    async fn switches_are_off_until_turned_on() {
        let db = fresh_in_memory_db().await;
        assert!(!get_relay_enabled(&db.conn).await.unwrap());
        assert!(!get_relay_srn_enabled(&db.conn).await.unwrap());

        set_relay_enabled(&db.conn, true).await.unwrap();
        assert!(get_relay_enabled(&db.conn).await.unwrap());
        assert!(!get_relay_srn_enabled(&db.conn).await.unwrap());

        set_relay_srn_enabled(&db.conn, true).await.unwrap();
        assert!(get_relay_srn_enabled(&db.conn).await.unwrap());

        set_relay_enabled(&db.conn, false).await.unwrap();
        assert!(!get_relay_enabled(&db.conn).await.unwrap());
        assert!(get_relay_srn_enabled(&db.conn).await.unwrap());
        assert_eq!(
            app_metadata_service::get_value(&db.conn, RELAY_ENABLED_KEY)
                .await
                .unwrap()
                .as_deref(),
            Some("false")
        );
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
        touch_relay_device(&db.conn, row.id, "own-3").await.unwrap();
        let touched = get_relay_device(&db.conn, row.id).await.unwrap().unwrap();
        assert_eq!(touched.last_relay_id.as_deref(), Some("own-3"));
        let seen = touched.last_seen_at.expect("seen");
        assert!(seen >= before - chrono::Duration::seconds(1), "{seen}");
        assert_eq!(touched.name, "Work phone");
        assert_eq!(touched.created_at, row.created_at);

        touch_relay_device(&db.conn, row.id, "srn").await.unwrap();
        let touched = get_relay_device(&db.conn, row.id).await.unwrap().unwrap();
        assert_eq!(touched.last_relay_id.as_deref(), Some("srn"));

        delete_relay_device(&db.conn, row.id).await.unwrap();
        // Gone: touching and deleting again do nothing and do not fail.
        touch_relay_device(&db.conn, row.id, "srn").await.unwrap();
        delete_relay_device(&db.conn, row.id).await.unwrap();
        assert!(list_relay_devices(&db.conn).await.unwrap().is_empty());
    }
}
