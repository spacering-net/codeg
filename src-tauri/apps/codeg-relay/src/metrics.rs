//! Prometheus text exposition, written by hand: counters and gauges only.
//! Host ids never appear in full, only as [`host_tag`].

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use codeg_relay_proto::sha256;

/// Counter families: name and help text.
const COUNTERS: &[(&str, &str)] = &[
    (LOGINS, "Host control logins by result."),
    (
        REPLACED,
        "Host control connections replaced by a newer one.",
    ),
    (DEVICE_CONNECTS, "Device connections by kind and result."),
    (
        DATA_TICKETS,
        "Host data connections by ticket check result.",
    ),
    (
        RATE_LIMITED,
        "Sockets refused by a rate or concurrency limit, by scope.",
    ),
    (JWKS_FETCHES, "SpaceRing JWKS fetches by result."),
];

pub(crate) const LOGINS: &str = "codeg_relay_host_logins_total";
pub(crate) const REPLACED: &str = "codeg_relay_host_replaced_total";
pub(crate) const DEVICE_CONNECTS: &str = "codeg_relay_device_connects_total";
pub(crate) const DATA_TICKETS: &str = "codeg_relay_data_tickets_total";
pub(crate) const RATE_LIMITED: &str = "codeg_relay_rate_limited_total";
pub(crate) const JWKS_FETCHES: &str = "codeg_relay_jwks_fetches_total";

/// 8 hex characters of SHA-256(hostId): enough to tell Hosts apart in logs
/// and metrics without publishing their ids.
pub(crate) fn host_tag(host_id: &str) -> String {
    let digest = sha256(host_id.as_bytes());
    let mut out = String::with_capacity(8);
    for byte in &digest[..4] {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[derive(Default)]
pub(crate) struct Metrics {
    series: Mutex<BTreeMap<String, u64>>,
    /// Bytes forwarded from Devices to Hosts.
    pub bytes_up: AtomicU64,
    /// Bytes forwarded from Hosts to Devices.
    pub bytes_down: AtomicU64,
}

/// Point-in-time values rendered as gauges.
#[derive(Debug, Default)]
pub(crate) struct Gauges {
    pub hosts_online: usize,
    pub conns_pending: usize,
    pub conns_spliced: usize,
    /// Ids of account pairing tickets held against replay.
    pub account_tickets: usize,
    /// `(host_tag, spliced + pending)`.
    pub per_host: Vec<(String, usize)>,
    pub draining: bool,
    /// Open WebSockets and `--max-sockets` (0 = no limit).
    pub sockets: u32,
    pub sockets_max: u32,
    /// Unauthenticated WebSockets and `--max-preauth` (0 = no limit).
    pub preauth: u32,
    pub preauth_max: u32,
    /// SRN mode: keys in the cached JWKS.
    pub jwks_keys: Option<usize>,
    /// SRN mode: seconds since the cached JWKS was fetched.
    pub jwks_age_secs: Option<i64>,
}

fn series_key(family: &str, labels: &[(&str, &str)]) -> String {
    let mut key = String::from(family);
    if !labels.is_empty() {
        key.push('{');
        for (idx, (name, value)) in labels.iter().enumerate() {
            if idx > 0 {
                key.push(',');
            }
            let _ = write!(key, "{name}=\"{}\"", escape(value));
        }
        key.push('}');
    }
    key
}

fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

impl Metrics {
    pub fn inc(&self, family: &'static str, labels: &[(&str, &str)]) {
        let key = series_key(family, labels);
        let mut series = self.series.lock().unwrap_or_else(PoisonError::into_inner);
        *series.entry(key).or_insert(0) += 1;
    }

    #[cfg(test)]
    pub fn get(&self, family: &str, labels: &[(&str, &str)]) -> u64 {
        let key = series_key(family, labels);
        let series = self.series.lock().unwrap_or_else(PoisonError::into_inner);
        series.get(&key).copied().unwrap_or(0)
    }

    pub fn render(&self, gauges: &Gauges) -> String {
        let mut out = String::new();
        {
            let series = self.series.lock().unwrap_or_else(PoisonError::into_inner);
            for (family, help) in COUNTERS {
                let _ = writeln!(out, "# HELP {family} {help}");
                let _ = writeln!(out, "# TYPE {family} counter");
                let prefix = format!("{family}{{");
                for (key, value) in series.iter() {
                    if key == family || key.starts_with(&prefix) {
                        let _ = writeln!(out, "{key} {value}");
                    }
                }
            }
        }

        let family = "codeg_relay_forwarded_bytes_total";
        let _ = writeln!(
            out,
            "# HELP {family} Bytes forwarded between Devices and Hosts."
        );
        let _ = writeln!(out, "# TYPE {family} counter");
        let _ = writeln!(
            out,
            "{family}{{dir=\"device_to_host\"}} {}",
            self.bytes_up.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            out,
            "{family}{{dir=\"host_to_device\"}} {}",
            self.bytes_down.load(Ordering::Relaxed)
        );

        gauge(
            &mut out,
            "codeg_relay_hosts_online",
            "Hosts with a control connection.",
            gauges.hosts_online,
        );
        gauge(
            &mut out,
            "codeg_relay_conns_pending",
            "Device connections waiting for the Host's data connection.",
            gauges.conns_pending,
        );
        gauge(
            &mut out,
            "codeg_relay_conns_spliced",
            "Spliced Device connections.",
            gauges.conns_spliced,
        );
        gauge(
            &mut out,
            "codeg_relay_account_tickets",
            "Account pairing ticket ids held against replay (new account pairings are refused at the maximum).",
            gauges.account_tickets,
        );
        gauge(
            &mut out,
            "codeg_relay_draining",
            "1 while the relay is draining.",
            usize::from(gauges.draining),
        );
        gauge(
            &mut out,
            "codeg_relay_sockets",
            "Open WebSocket connections of every kind.",
            gauges.sockets as usize,
        );
        gauge(
            &mut out,
            "codeg_relay_sockets_max",
            "--max-sockets (0 = no limit).",
            gauges.sockets_max as usize,
        );
        gauge(
            &mut out,
            "codeg_relay_preauth_sockets",
            "WebSocket connections that have not authenticated yet.",
            gauges.preauth as usize,
        );
        gauge(
            &mut out,
            "codeg_relay_preauth_sockets_max",
            "--max-preauth (0 = no limit).",
            gauges.preauth_max as usize,
        );
        if let Some(keys) = gauges.jwks_keys {
            gauge(
                &mut out,
                "codeg_relay_jwks_keys",
                "Keys in the cached SpaceRing JWKS.",
                keys,
            );
        }
        if let Some(age) = gauges.jwks_age_secs {
            gauge(
                &mut out,
                "codeg_relay_jwks_age_seconds",
                "Seconds since the cached SpaceRing JWKS was fetched.",
                usize::try_from(age).unwrap_or(0),
            );
        }

        let family = "codeg_relay_host_conns";
        let _ = writeln!(
            out,
            "# HELP {family} Device connections per Host (label: hash prefix of the host id)."
        );
        let _ = writeln!(out, "# TYPE {family} gauge");
        for (tag, conns) in &gauges.per_host {
            let _ = writeln!(out, "{family}{{host=\"{tag}\"}} {conns}");
        }

        let family = "codeg_relay_build_info";
        let _ = writeln!(out, "# HELP {family} Relay version.");
        let _ = writeln!(out, "# TYPE {family} gauge");
        let _ = writeln!(
            out,
            "{family}{{version=\"{}\",protocol=\"{}\"}} 1",
            env!("CARGO_PKG_VERSION"),
            codeg_relay_proto::PROTOCOL_VERSION
        );
        out
    }
}

fn gauge(out: &mut String, name: &str, help: &str, value: usize) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} gauge");
    let _ = writeln!(out, "{name} {value}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_tag_is_short_and_stable() {
        let tag = host_tag("abcdefghijklmnopqrstuvwxyz");
        assert_eq!(tag.len(), 8);
        assert_eq!(tag, host_tag("abcdefghijklmnopqrstuvwxyz"));
        assert_ne!(tag, host_tag("bbcdefghijklmnopqrstuvwxyz"));
    }

    #[test]
    fn render_groups_series_by_family() {
        let metrics = Metrics::default();
        metrics.inc(LOGINS, &[("result", "ok")]);
        metrics.inc(LOGINS, &[("result", "ok")]);
        metrics.inc(LOGINS, &[("result", "bad_key")]);
        metrics.inc(REPLACED, &[]);
        metrics.bytes_up.fetch_add(7, Ordering::Relaxed);
        assert_eq!(metrics.get(LOGINS, &[("result", "ok")]), 2);
        let text = metrics.render(&Gauges {
            hosts_online: 2,
            per_host: vec![("0123abcd".into(), 3)],
            sockets: 5,
            sockets_max: 4096,
            jwks_age_secs: Some(42),
            account_tickets: 3,
            ..Gauges::default()
        });
        assert!(text.contains("codeg_relay_host_logins_total{result=\"ok\"} 2\n"));
        assert!(text.contains("codeg_relay_host_logins_total{result=\"bad_key\"} 1\n"));
        assert!(text.contains("codeg_relay_host_replaced_total 1\n"));
        assert!(text.contains("codeg_relay_forwarded_bytes_total{dir=\"device_to_host\"} 7\n"));
        assert!(text.contains("codeg_relay_hosts_online 2\n"));
        assert!(text.contains("codeg_relay_host_conns{host=\"0123abcd\"} 3\n"));
        assert!(text.contains("# TYPE codeg_relay_host_logins_total counter\n"));
        assert!(text.contains("codeg_relay_sockets 5\n"));
        assert!(text.contains("codeg_relay_sockets_max 4096\n"));
        assert!(text.contains("codeg_relay_preauth_sockets 0\n"));
        assert!(text.contains("codeg_relay_jwks_age_seconds 42\n"));
        assert!(text.contains("codeg_relay_account_tickets 3\n"));
        assert!(!text.contains("codeg_relay_jwks_keys"));
    }
}
