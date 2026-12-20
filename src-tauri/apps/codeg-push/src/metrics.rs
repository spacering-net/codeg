//! Prometheus text exposition, written by hand (design §3.6). No label
//! names a device, a token, a handle or an address.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

pub(crate) const SEND: &str = "push_send_total";
pub(crate) const REGISTER: &str = "push_register_total";
pub(crate) const RATE_LIMITED: &str = "push_rate_limited_total";
pub(crate) const CREDENTIAL_REFRESH: &str = "push_credential_refresh_total";
const UPSTREAM_SECONDS: &str = "push_upstream_seconds";

/// Counter families: name and help text.
const COUNTERS: &[(&str, &str)] = &[
    (SEND, "Send requests by platform and outcome."),
    (REGISTER, "Register requests by platform and outcome."),
    (
        RATE_LIMITED,
        "Requests refused by a rate or concurrency limit, by scope.",
    ),
    (
        CREDENTIAL_REFRESH,
        "Upstream credentials minted or fetched, by platform and outcome.",
    ),
];

/// Upper bounds of the upstream latency histogram, in seconds.
const BUCKETS: &[f64] = &[0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0];

#[derive(Default)]
struct Histogram {
    /// Cumulative counts per bucket of [`BUCKETS`].
    counts: Vec<u64>,
    sum: f64,
    count: u64,
}

#[derive(Default)]
struct Series {
    counters: BTreeMap<String, u64>,
    /// `push_upstream_seconds` per platform.
    upstream: BTreeMap<&'static str, Histogram>,
}

#[derive(Default)]
pub(crate) struct Metrics {
    series: Mutex<Series>,
}

/// Point-in-time values rendered as gauges.
#[derive(Debug, Default)]
pub(crate) struct Gauges {
    pub inflight: usize,
    pub inflight_max: usize,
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
    fn series(&self) -> std::sync::MutexGuard<'_, Series> {
        self.series.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn inc(&self, family: &'static str, labels: &[(&str, &str)]) {
        let key = series_key(family, labels);
        *self.series().counters.entry(key).or_insert(0) += 1;
    }

    pub fn observe_upstream(&self, platform: &'static str, elapsed: Duration) {
        let seconds = elapsed.as_secs_f64();
        let mut series = self.series();
        let histogram = series.upstream.entry(platform).or_default();
        if histogram.counts.is_empty() {
            histogram.counts = vec![0; BUCKETS.len()];
        }
        for (bound, count) in BUCKETS.iter().zip(histogram.counts.iter_mut()) {
            if seconds <= *bound {
                *count += 1;
            }
        }
        histogram.sum += seconds;
        histogram.count += 1;
    }

    #[cfg(test)]
    pub fn get(&self, family: &str, labels: &[(&str, &str)]) -> u64 {
        let key = series_key(family, labels);
        self.series().counters.get(&key).copied().unwrap_or(0)
    }

    pub fn render(&self, gauges: &Gauges) -> String {
        let mut out = String::new();
        let series = self.series();
        for (family, help) in COUNTERS {
            let _ = writeln!(out, "# HELP {family} {help}");
            let _ = writeln!(out, "# TYPE {family} counter");
            let prefix = format!("{family}{{");
            for (key, value) in &series.counters {
                if key == family || key.starts_with(&prefix) {
                    let _ = writeln!(out, "{key} {value}");
                }
            }
        }

        let _ = writeln!(
            out,
            "# HELP {UPSTREAM_SECONDS} Time APNs and FCM took to answer a send, by platform."
        );
        let _ = writeln!(out, "# TYPE {UPSTREAM_SECONDS} histogram");
        for (platform, histogram) in &series.upstream {
            for (bound, count) in BUCKETS.iter().zip(&histogram.counts) {
                let _ = writeln!(
                    out,
                    "{UPSTREAM_SECONDS}_bucket{{platform=\"{platform}\",le=\"{bound}\"}} {count}"
                );
            }
            let _ = writeln!(
                out,
                "{UPSTREAM_SECONDS}_bucket{{platform=\"{platform}\",le=\"+Inf\"}} {}",
                histogram.count
            );
            let _ = writeln!(
                out,
                "{UPSTREAM_SECONDS}_sum{{platform=\"{platform}\"}} {}",
                histogram.sum
            );
            let _ = writeln!(
                out,
                "{UPSTREAM_SECONDS}_count{{platform=\"{platform}\"}} {}",
                histogram.count
            );
        }
        drop(series);

        gauge(
            &mut out,
            "push_inflight",
            "Upstream requests in progress.",
            gauges.inflight,
        );
        gauge(
            &mut out,
            "push_inflight_max",
            "Upstream requests allowed at once; more are refused with 503.",
            gauges.inflight_max,
        );
        let family = "push_build_info";
        let _ = writeln!(out, "# HELP {family} Gateway version.");
        let _ = writeln!(out, "# TYPE {family} gauge");
        let _ = writeln!(
            out,
            "{family}{{version=\"{}\"}} 1",
            env!("CARGO_PKG_VERSION")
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
    fn render_groups_counters_and_histograms() {
        let metrics = Metrics::default();
        metrics.inc(SEND, &[("platform", "apns"), ("outcome", "delivered")]);
        metrics.inc(SEND, &[("platform", "apns"), ("outcome", "delivered")]);
        metrics.inc(SEND, &[("platform", "fcm"), ("outcome", "upstream_config")]);
        metrics.inc(RATE_LIMITED, &[("scope", "send_handle")]);
        metrics.observe_upstream("apns", Duration::from_millis(40));
        metrics.observe_upstream("apns", Duration::from_secs(3));
        assert_eq!(
            metrics.get(SEND, &[("platform", "apns"), ("outcome", "delivered")]),
            2
        );
        let text = metrics.render(&Gauges {
            inflight: 3,
            inflight_max: 256,
        });
        assert!(text.contains("# TYPE push_send_total counter\n"));
        assert!(text.contains("push_send_total{platform=\"apns\",outcome=\"delivered\"} 2\n"));
        assert!(text.contains("push_send_total{platform=\"fcm\",outcome=\"upstream_config\"} 1\n"));
        assert!(text.contains("push_rate_limited_total{scope=\"send_handle\"} 1\n"));
        assert!(text.contains("# TYPE push_upstream_seconds histogram\n"));
        assert!(text.contains("push_upstream_seconds_bucket{platform=\"apns\",le=\"0.025\"} 0\n"));
        assert!(text.contains("push_upstream_seconds_bucket{platform=\"apns\",le=\"0.05\"} 1\n"));
        assert!(text.contains("push_upstream_seconds_bucket{platform=\"apns\",le=\"5\"} 2\n"));
        assert!(text.contains("push_upstream_seconds_bucket{platform=\"apns\",le=\"+Inf\"} 2\n"));
        assert!(text.contains("push_upstream_seconds_count{platform=\"apns\"} 2\n"));
        assert!(text.contains("push_inflight 3\n"));
        assert!(text.contains("push_inflight_max 256\n"));
        assert!(text.contains("push_build_info{version=\""));
    }
}
