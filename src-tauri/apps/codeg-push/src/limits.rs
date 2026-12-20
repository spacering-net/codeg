//! Token buckets (design §3.5). Each node counts on its own: with three
//! nodes the real ceiling is three times these, which is still plenty.

use std::collections::HashMap;
use std::hash::Hash;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

/// Entries kept per limiter before full (idle) buckets are pruned.
const PRUNE_AT: usize = 4096;
/// Hard cap on entries per limiter. Buckets that are still draining cannot
/// be pruned (that would hand their key a fresh burst), so many new keys in
/// a short time would otherwise grow the map without bound. At about 100
/// bytes an entry this is a few MB per limiter.
const MAX_KEYS: usize = 65_536;
/// Pruning walks the whole map: at most this often.
const PRUNE_EVERY: Duration = Duration::from_secs(1);
/// The shared overflow bucket's size and refill, in multiples of one key's:
/// while the map is full, every key it does not hold draws from one bucket
/// of 16 keys' worth (register: 480 at once, then 16 a minute; send per
/// handle: 480, then 8 a second; send per address: 1920, then 64 a
/// second). Enough for the newcomers of a normal minute on a node, and
/// still a fixed total, so filling the map cannot lock new keys out.
const OVERFLOW_FACTOR: u32 = 16;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The key per-address limits count under (as the relay does): IPv4 as is,
/// IPv4-mapped IPv6 as IPv4, other IPv6 by its /64 (one subscriber usually
/// holds a whole /64).
pub(crate) fn ip_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return IpAddr::V4(v4);
            }
            let s = v6.segments();
            IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
    }
}

/// A token bucket's shape: `burst` tokens at most, one more every `every`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    pub burst: u32,
    pub every: Duration,
}

impl Rate {
    pub const fn new(burst: u32, every: Duration) -> Rate {
        Rate { burst, every }
    }

    /// `burst == 0` turns the limit off.
    fn unlimited(&self) -> bool {
        self.burst == 0 || self.every.is_zero()
    }

    /// Tokens earned in `elapsed` (a division, so whole periods come out
    /// exact).
    fn earned(&self, elapsed: Duration) -> f64 {
        elapsed.as_secs_f64() / self.every.as_secs_f64()
    }
}

struct Bucket {
    tokens: f64,
    at: Instant,
}

impl Bucket {
    fn full(rate: Rate, now: Instant) -> Bucket {
        Bucket {
            tokens: f64::from(rate.burst),
            at: now,
        }
    }

    /// Refills for the time since the last call, then takes one token;
    /// `Err` is how long until there is one.
    fn take(&mut self, rate: Rate, now: Instant) -> Result<(), Duration> {
        let elapsed = now.saturating_duration_since(self.at);
        self.tokens = (self.tokens + rate.earned(elapsed)).min(f64::from(rate.burst));
        if now > self.at {
            self.at = now;
        }
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Ok(())
        } else {
            Err(rate.every.mul_f64(1.0 - self.tokens))
        }
    }
}

struct Buckets<K> {
    map: HashMap<K, Bucket>,
    pruned_at: Option<Instant>,
    /// Shared by the keys the full map cannot take; made on first use.
    overflow: Option<Bucket>,
}

/// One token bucket per key, at most `cap` keys. While the map is full of
/// buckets that are still draining, a key it does not hold draws from one
/// shared overflow bucket ([`OVERFLOW_FACTOR`]) and gets no entry; the keys
/// it holds keep their own buckets. Memory stays bounded, the keys already
/// counted keep what they used, and someone who fills the map (65,536 IPv6
/// /64s are one /48) cannot lock every new key out: newcomers share a fixed
/// quota instead.
pub(crate) struct RateLimiter<K> {
    rate: Rate,
    overflow_rate: Rate,
    cap: usize,
    buckets: Mutex<Buckets<K>>,
}

impl<K: Hash + Eq + Clone> RateLimiter<K> {
    pub fn new(rate: Rate) -> RateLimiter<K> {
        RateLimiter::with_cap(rate, MAX_KEYS)
    }

    fn with_cap(rate: Rate, cap: usize) -> RateLimiter<K> {
        RateLimiter {
            rate,
            overflow_rate: Rate::new(
                rate.burst.saturating_mul(OVERFLOW_FACTOR),
                rate.every / OVERFLOW_FACTOR,
            ),
            cap,
            buckets: Mutex::new(Buckets {
                map: HashMap::new(),
                pruned_at: None,
                overflow: None,
            }),
        }
    }

    /// Takes one token for `key`. `Err` carries how long until the next
    /// token (the `Retry-After`); nothing is taken then.
    pub fn try_acquire(&self, key: &K, now: Instant) -> Result<(), Duration> {
        if self.rate.unlimited() {
            return Ok(());
        }
        let rate = self.rate;
        let burst = f64::from(rate.burst);
        let mut guard = lock(&self.buckets);
        let buckets = &mut *guard;
        if !buckets.map.contains_key(key) && buckets.map.len() >= PRUNE_AT.min(self.cap) {
            let due = buckets
                .pruned_at
                .is_none_or(|at| now.saturating_duration_since(at) >= PRUNE_EVERY);
            if due {
                // A bucket that has filled up again is the same as none.
                buckets.map.retain(|_, bucket| {
                    bucket.tokens + rate.earned(now.saturating_duration_since(bucket.at)) < burst
                });
                buckets.pruned_at = Some(now);
            }
            if buckets.map.len() >= self.cap {
                let overflow_rate = self.overflow_rate;
                return buckets
                    .overflow
                    .get_or_insert_with(|| Bucket::full(overflow_rate, now))
                    .take(overflow_rate, now);
            }
        }
        buckets
            .map
            .entry(key.clone())
            .or_insert_with(|| Bucket::full(rate, now))
            .take(rate, now)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        lock(&self.buckets).map.len()
    }
}

/// Whole seconds for a `Retry-After` header, at least 1.
pub(crate) fn retry_after_secs(wait: Duration) -> u64 {
    wait.as_secs_f64().ceil().max(1.0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn ip(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, last))
    }

    #[test]
    fn register_rate_bursts_30_then_one_a_minute() {
        let now = Instant::now();
        let limiter = RateLimiter::new(Rate::new(30, Duration::from_secs(60)));
        for _ in 0..30 {
            assert!(limiter.try_acquire(&ip(1), now).is_ok());
        }
        let wait = limiter.try_acquire(&ip(1), now).unwrap_err();
        assert_eq!(retry_after_secs(wait), 60);
        // Another address has its own bucket.
        assert!(limiter.try_acquire(&ip(2), now).is_ok());
        assert!(limiter
            .try_acquire(&ip(1), now + Duration::from_secs(59))
            .is_err());
        assert!(limiter
            .try_acquire(&ip(1), now + Duration::from_secs(60))
            .is_ok());
        assert!(limiter
            .try_acquire(&ip(1), now + Duration::from_secs(61))
            .is_err());
    }

    #[test]
    fn handle_rate_bursts_30_then_one_every_two_seconds() {
        let now = Instant::now();
        let limiter = RateLimiter::new(Rate::new(30, Duration::from_secs(2)));
        let key = [7u8; 16];
        for _ in 0..30 {
            assert!(limiter.try_acquire(&key, now).is_ok());
        }
        let wait = limiter.try_acquire(&key, now).unwrap_err();
        assert_eq!(retry_after_secs(wait), 2);
        let later = now + Duration::from_secs(1);
        let wait = limiter.try_acquire(&key, later).unwrap_err();
        assert_eq!(retry_after_secs(wait), 1);
        assert!(limiter
            .try_acquire(&key, now + Duration::from_secs(2))
            .is_ok());
        // An hour of steady sending: ~1800 more.
        let mut sent = 0;
        let mut at = now + Duration::from_secs(2);
        while at < now + Duration::from_secs(3602) {
            at += Duration::from_millis(500);
            if limiter.try_acquire(&key, at).is_ok() {
                sent += 1;
            }
        }
        assert!((1799..=1801).contains(&sent), "{sent}");
    }

    #[test]
    fn send_ip_rate_bursts_120_then_four_a_second() {
        let now = Instant::now();
        let limiter = RateLimiter::new(Rate::new(120, Duration::from_millis(250)));
        for _ in 0..120 {
            assert!(limiter.try_acquire(&ip(1), now).is_ok());
        }
        assert!(limiter.try_acquire(&ip(1), now).is_err());
        let second = now + Duration::from_secs(1);
        for _ in 0..4 {
            assert!(limiter.try_acquire(&ip(1), second).is_ok());
        }
        assert!(limiter.try_acquire(&ip(1), second).is_err());
    }

    #[test]
    fn zero_burst_is_unlimited() {
        let now = Instant::now();
        let limiter = RateLimiter::new(Rate::new(0, Duration::from_secs(1)));
        for _ in 0..10_000 {
            assert!(limiter.try_acquire(&ip(1), now).is_ok());
        }
    }

    #[test]
    fn full_buckets_are_pruned() {
        let now = Instant::now();
        let limiter = RateLimiter::new(Rate::new(1, Duration::from_secs(1)));
        for n in 0..PRUNE_AT {
            assert!(limiter.try_acquire(&(n as u32), now).is_ok());
        }
        assert!(limiter
            .try_acquire(&u32::MAX, now + Duration::from_secs(2))
            .is_ok());
        assert_eq!(limiter.len(), 1);
    }

    #[test]
    fn new_keys_cannot_grow_the_map_past_its_cap() {
        let now = Instant::now();
        // The register limit: buckets stay drained for a long time.
        let rate = Rate::new(30, Duration::from_secs(60));
        let limiter = RateLimiter::with_cap(rate, 64);
        // Fill the map, then flood it with new keys before anything refills.
        let mut admitted = 0;
        for n in 0..10_000u32 {
            let result = limiter.try_acquire(&n, now + Duration::from_millis(u64::from(n)));
            if n < 64 {
                assert!(result.is_ok(), "key {n}");
            } else if result.is_ok() {
                admitted += 1;
            }
            assert!(limiter.len() <= 64);
        }
        // The newcomers shared one quota: 16 keys' burst (480), plus 16 a
        // minute over the ten seconds the flood took (2 more).
        assert!((480..=483).contains(&admitted), "{admitted}");
        // Then it is spent, and a newcomer waits for the overflow's refill.
        let wait = limiter
            .try_acquire(&99_999, now + Duration::from_secs(10))
            .unwrap_err();
        assert!(
            wait <= Duration::from_secs(60) / OVERFLOW_FACTOR,
            "{wait:?}"
        );
        // The overflow refills: newcomers get in again while the map is full.
        assert!(limiter
            .try_acquire(&99_999, now + Duration::from_secs(20))
            .is_ok());
        assert_eq!(limiter.len(), 64);
        // Keys already held keep their own buckets: still working, still
        // limited by what they used.
        let later = now + Duration::from_secs(20);
        for _ in 0..29 {
            assert!(limiter.try_acquire(&7, later).is_ok());
        }
        assert!(limiter.try_acquire(&7, later).is_err());
        // Once buckets have refilled, pruning makes room for own buckets
        // again.
        let refilled = now + Duration::from_secs(60 * 31);
        assert!(limiter.try_acquire(&123_456, refilled).is_ok());
        assert_eq!(limiter.len(), 1);
    }

    #[test]
    fn the_default_cap_holds_under_a_flood() {
        let now = Instant::now();
        let limiter = RateLimiter::new(Rate::new(30, Duration::from_secs(60)));
        let mut refused = 0;
        for n in 0..(MAX_KEYS as u32 + 5_000) {
            if limiter.try_acquire(&n, now).is_err() {
                refused += 1;
            }
        }
        assert_eq!(limiter.len(), MAX_KEYS);
        // 480 of the 5,000 past the cap got in through the overflow.
        assert_eq!(refused, 5_000 - 480);
        assert!(limiter.try_acquire(&0, now).is_ok());
    }

    #[test]
    fn ipv6_keys_group_by_prefix() {
        let a: IpAddr = "2001:db8:1:2:aaaa::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:bbbb::2".parse().unwrap();
        let c: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert_eq!(ip_key(a), ip_key(b));
        assert_ne!(ip_key(a), ip_key(c));
        let mapped: IpAddr = "::ffff:192.0.2.7".parse().unwrap();
        assert_eq!(ip_key(mapped), "192.0.2.7".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn retry_after_rounds_up() {
        assert_eq!(retry_after_secs(Duration::ZERO), 1);
        assert_eq!(retry_after_secs(Duration::from_millis(1001)), 2);
        assert_eq!(retry_after_secs(Duration::from_secs(60)), 60);
    }
}
