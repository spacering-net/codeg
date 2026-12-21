//! Which paired devices each relay is told about (plan §6.2).
//!
//! Relays differ in how many devices they admit (`limits.devices`), so each
//! one gets the devices seen most recently, as many as it takes. A device
//! left out of a relay can still come in through another one.

use std::collections::HashSet;

use codeg_relay_proto::DeviceEntry;

use crate::db::entities::relay_device;

/// The devices in the order a quota keeps them: seen most recently first,
/// never-seen ones after those, newer pairings before older ones.
pub fn by_recency(devices: &[relay_device::Model]) -> Vec<&relay_device::Model> {
    let mut sorted: Vec<&relay_device::Model> = devices.iter().collect();
    sorted.sort_by(|a, b| {
        b.last_seen_at
            .cmp(&a.last_seen_at)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| b.id.cmp(&a.id))
    });
    sorted
}

/// The ids of the devices a relay admitting `limit` devices keeps (`None`:
/// no known limit, all of them).
pub fn kept_ids(devices: &[relay_device::Model], limit: Option<u32>) -> HashSet<i32> {
    let limit = limit.map_or(usize::MAX, |limit| limit as usize);
    by_recency(devices)
        .into_iter()
        .take(limit)
        .map(|device| device.id)
        .collect()
}

/// What `devices.sync` carries to a relay admitting `limit` devices.
pub fn entries_for(devices: &[relay_device::Model], limit: Option<u32>) -> Vec<DeviceEntry> {
    let limit = limit.map_or(usize::MAX, |limit| limit as usize);
    by_recency(devices)
        .into_iter()
        .take(limit)
        .map(|device| DeviceEntry {
            tag: device.tag.clone(),
            token_hash: device.token_hash.clone(),
        })
        .collect()
}

/// The tighter of a relay's announced limit and the `max` it answered a
/// rejected sync with.
pub fn effective_limit(announced: Option<u32>, rejected_max: Option<u32>) -> Option<u32> {
    match (announced, rejected_max) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::*;

    fn device(id: i32, created: i64, seen: Option<i64>) -> relay_device::Model {
        relay_device::Model {
            id,
            name: format!("d{id}"),
            user_agent: String::new(),
            noise_pk: format!("pk{id}"),
            tag: format!("tag{id}"),
            token_hash: format!("hash{id}"),
            created_at: Utc.timestamp_opt(created, 0).unwrap(),
            last_seen_at: seen.map(|s| Utc.timestamp_opt(s, 0).unwrap()),
            last_relay_id: None,
            inactive_hours: 0,
            counted_hour: 0,
            device_group: None,
        }
    }

    #[test]
    fn a_quota_keeps_the_most_recently_seen_devices() {
        let devices = vec![
            device(1, 100, Some(500)),
            device(2, 200, None),
            device(3, 300, Some(900)),
            device(4, 400, Some(700)),
        ];
        let entries = entries_for(&devices, Some(2));
        assert_eq!(
            entries.iter().map(|e| e.tag.as_str()).collect::<Vec<_>>(),
            vec!["tag3", "tag4"]
        );
        assert_eq!(kept_ids(&devices, Some(3)), HashSet::from([3, 4, 1]));
        assert_eq!(kept_ids(&devices, None).len(), 4);
        assert!(entries_for(&devices, Some(0)).is_empty());
    }

    #[test]
    fn never_seen_devices_come_last_newest_first() {
        let devices = vec![
            device(1, 100, None),
            device(2, 200, None),
            device(3, 50, Some(1)),
        ];
        let order: Vec<i32> = by_recency(&devices).iter().map(|d| d.id).collect();
        assert_eq!(order, vec![3, 2, 1]);
    }

    #[test]
    fn the_tighter_limit_applies() {
        assert_eq!(effective_limit(Some(4), Some(2)), Some(2));
        assert_eq!(effective_limit(Some(4), None), Some(4));
        assert_eq!(effective_limit(None, Some(3)), Some(3));
        assert_eq!(effective_limit(None, None), None);
    }
}
