//! Rate and bandwidth limits: the per-Host bandwidth token bucket, per-IP
//! rate limiters (new sockets, pairing gate failures), the per-IP
//! concurrency limit on unauthenticated sockets and the relay-wide caps on
//! open and unauthenticated sockets.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

/// Entries kept per limiter before idle ones are pruned.
const PRUNE_AT: usize = 4096;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The key rate limits are counted under: IPv4 addresses as they are,
/// IPv4-mapped IPv6 as IPv4, other IPv6 addresses by their /64 (one
/// subscriber usually holds a whole /64).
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

/// Bandwidth limit shared by both directions of every spliced connection of
/// one Host. Holds at most one second of traffic; a frame larger than the
/// available budget is sent after a proportional wait (the balance goes
/// negative), so frames are never split or dropped.
pub(crate) struct TokenBucket {
    state: Mutex<BucketState>,
}

struct BucketState {
    /// Bytes per second; 0 = unlimited.
    rate: u64,
    tokens: f64,
    at: Instant,
}

impl TokenBucket {
    pub fn new(rate: u64, now: Instant) -> TokenBucket {
        TokenBucket {
            state: Mutex::new(BucketState {
                rate,
                tokens: rate as f64,
                at: now,
            }),
        }
    }

    pub fn set_rate(&self, rate: u64) {
        let mut state = lock(&self.state);
        if state.rate != rate {
            state.rate = rate;
            state.tokens = state.tokens.min(rate as f64);
        }
    }

    /// Takes `n` bytes at `now` and returns how long the sender must wait
    /// before sending them.
    pub fn reserve(&self, n: u64, now: Instant) -> Duration {
        let mut state = lock(&self.state);
        if state.rate == 0 {
            return Duration::ZERO;
        }
        let rate = state.rate as f64;
        let elapsed = now.saturating_duration_since(state.at).as_secs_f64();
        state.tokens = (state.tokens + elapsed * rate).min(rate);
        if now > state.at {
            state.at = now;
        }
        state.tokens -= n as f64;
        if state.tokens >= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(-state.tokens / rate)
        }
    }

    /// Waits until `n` bytes may be sent.
    pub async fn take(&self, n: u64) {
        let wait = self.reserve(n, Instant::now());
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
}

/// `per_minute` events per key per minute, as a token bucket refilled
/// continuously (bursts up to `per_minute`). `per_minute == 0` disables it.
pub(crate) struct IpRateLimiter {
    per_minute: u32,
    buckets: Mutex<HashMap<IpAddr, RateBucket>>,
}

struct RateBucket {
    tokens: f64,
    at: Instant,
}

impl IpRateLimiter {
    pub fn new(per_minute: u32) -> IpRateLimiter {
        IpRateLimiter {
            per_minute,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    fn capacity(&self) -> f64 {
        f64::from(self.per_minute)
    }

    fn refill(&self, bucket: &mut RateBucket, now: Instant) {
        let elapsed = now.saturating_duration_since(bucket.at).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * self.capacity() / 60.0).min(self.capacity());
        if now > bucket.at {
            bucket.at = now;
        }
    }

    /// Records one event for `key`; `false` when the limit is reached (the
    /// event is not recorded then).
    pub fn try_acquire(&self, key: IpAddr, now: Instant) -> bool {
        if self.per_minute == 0 {
            return true;
        }
        let mut buckets = lock(&self.buckets);
        if buckets.len() >= PRUNE_AT && !buckets.contains_key(&key) {
            let capacity = self.capacity();
            buckets.retain(|_, bucket| {
                let elapsed = now.saturating_duration_since(bucket.at).as_secs_f64();
                bucket.tokens + elapsed * capacity / 60.0 < capacity
            });
        }
        let bucket = buckets.entry(key).or_insert(RateBucket {
            tokens: self.capacity(),
            at: now,
        });
        self.refill(bucket, now);
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Whether one more event would be allowed, without recording it.
    pub fn has_capacity(&self, key: IpAddr, now: Instant) -> bool {
        if self.per_minute == 0 {
            return true;
        }
        let mut buckets = lock(&self.buckets);
        match buckets.get_mut(&key) {
            None => true,
            Some(bucket) => {
                self.refill(bucket, now);
                bucket.tokens >= 1.0
            }
        }
    }
}

/// At most `max` holders at a time, relay-wide. `max == 0` only counts.
pub(crate) struct Slots {
    max: u32,
    used: AtomicU32,
}

/// One taken [`Slots`] place; given back on drop.
pub(crate) struct Slot(Arc<Slots>);

impl Slots {
    pub fn new(max: u32) -> Arc<Slots> {
        Arc::new(Slots {
            max,
            used: AtomicU32::new(0),
        })
    }

    pub fn try_take(self: &Arc<Self>) -> Option<Slot> {
        let mut used = self.used.load(Ordering::Acquire);
        loop {
            if self.max != 0 && used >= self.max {
                return None;
            }
            match self.used.compare_exchange_weak(
                used,
                used.saturating_add(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Slot(Arc::clone(self))),
                Err(now) => used = now,
            }
        }
    }

    pub fn used(&self) -> u32 {
        self.used.load(Ordering::Acquire)
    }

    pub fn max(&self) -> u32 {
        self.max
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.used.fetch_sub(1, Ordering::AcqRel);
    }
}

/// At most `max` concurrent unauthenticated sockets per key. `max == 0`
/// disables it.
pub(crate) struct ConcurrencyLimiter {
    max: u32,
    counts: Mutex<HashMap<IpAddr, u32>>,
}

/// One unauthenticated socket of a client address; released on drop.
pub(crate) struct IpPermit {
    limiter: Arc<ConcurrencyLimiter>,
    key: IpAddr,
}

/// What an unauthenticated socket holds until it authenticates or ends:
/// its place under the relay-wide and the per-address limit. A Host data
/// connection for a pending Device holds neither (see `http.rs`).
pub(crate) struct PreAuthPermit {
    _global: Option<Slot>,
    _ip: Option<IpPermit>,
}

impl PreAuthPermit {
    pub fn new(global: Slot, ip: IpPermit) -> PreAuthPermit {
        PreAuthPermit {
            _global: Some(global),
            _ip: Some(ip),
        }
    }

    /// Counted under no pre-auth limit.
    pub fn exempt() -> PreAuthPermit {
        PreAuthPermit {
            _global: None,
            _ip: None,
        }
    }
}

impl ConcurrencyLimiter {
    pub fn new(max: u32) -> Arc<ConcurrencyLimiter> {
        Arc::new(ConcurrencyLimiter {
            max,
            counts: Mutex::new(HashMap::new()),
        })
    }

    pub fn try_enter(self: &Arc<Self>, key: IpAddr) -> Option<IpPermit> {
        let mut counts = lock(&self.counts);
        let count = counts.entry(key).or_insert(0);
        if self.max != 0 && *count >= self.max {
            return None;
        }
        *count += 1;
        Some(IpPermit {
            limiter: Arc::clone(self),
            key,
        })
    }

    #[cfg(test)]
    fn current(&self, key: IpAddr) -> u32 {
        lock(&self.counts).get(&key).copied().unwrap_or(0)
    }
}

impl Drop for IpPermit {
    fn drop(&mut self) {
        let mut counts = lock(&self.limiter.counts);
        if let Some(count) = counts.get_mut(&self.key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.remove(&self.key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn ip(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, last))
    }

    #[test]
    fn unlimited_bucket_never_waits() {
        let now = Instant::now();
        let bucket = TokenBucket::new(0, now);
        assert_eq!(bucket.reserve(10_000_000, now), Duration::ZERO);
    }

    #[test]
    fn bucket_allows_one_second_then_paces() {
        let now = Instant::now();
        let bucket = TokenBucket::new(1000, now);
        assert_eq!(bucket.reserve(600, now), Duration::ZERO);
        assert_eq!(bucket.reserve(400, now), Duration::ZERO);
        // Empty: 500 more bytes cost half a second.
        let wait = bucket.reserve(500, now);
        assert!((wait.as_secs_f64() - 0.5).abs() < 1e-6, "{wait:?}");
        // After that half second plus one more second the bucket is full
        // again, never fuller than one second of traffic.
        let later = now + Duration::from_millis(3000);
        assert_eq!(bucket.reserve(1000, later), Duration::ZERO);
        let wait = bucket.reserve(1, later);
        assert!(wait > Duration::ZERO);
    }

    #[test]
    fn bucket_frame_larger_than_capacity_waits_proportionally() {
        let now = Instant::now();
        let bucket = TokenBucket::new(1000, now);
        let wait = bucket.reserve(3000, now);
        assert!((wait.as_secs_f64() - 2.0).abs() < 1e-6, "{wait:?}");
    }

    #[test]
    fn bucket_rate_change() {
        let now = Instant::now();
        let bucket = TokenBucket::new(1000, now);
        bucket.set_rate(0);
        assert_eq!(bucket.reserve(1_000_000, now), Duration::ZERO);
        bucket.set_rate(100);
        let wait = bucket.reserve(200, now);
        assert!(wait > Duration::ZERO);
    }

    #[test]
    fn rate_limiter_counts_per_key_and_refills() {
        let now = Instant::now();
        let limiter = IpRateLimiter::new(3);
        for _ in 0..3 {
            assert!(limiter.try_acquire(ip(1), now));
        }
        assert!(!limiter.try_acquire(ip(1), now));
        assert!(!limiter.has_capacity(ip(1), now));
        assert!(limiter.try_acquire(ip(2), now));
        // 3 per minute = one every 20 s.
        assert!(!limiter.try_acquire(ip(1), now + Duration::from_secs(19)));
        assert!(limiter.has_capacity(ip(1), now + Duration::from_secs(21)));
        assert!(limiter.try_acquire(ip(1), now + Duration::from_secs(21)));
        assert!(!limiter.try_acquire(ip(1), now + Duration::from_secs(22)));
    }

    #[test]
    fn rate_limiter_zero_is_unlimited() {
        let now = Instant::now();
        let limiter = IpRateLimiter::new(0);
        for _ in 0..1000 {
            assert!(limiter.try_acquire(ip(1), now));
        }
    }

    #[test]
    fn rate_limiter_prunes_full_buckets() {
        let now = Instant::now();
        let limiter = IpRateLimiter::new(1);
        for n in 0..PRUNE_AT {
            let key = IpAddr::V6(Ipv6Addr::new(1, 0, 0, n as u16, 0, 0, 0, 0));
            assert!(limiter.try_acquire(key, now));
        }
        // A minute later every bucket is full again and gets pruned.
        assert!(limiter.try_acquire(ip(9), now + Duration::from_secs(61)));
        assert_eq!(lock(&limiter.buckets).len(), 1);
    }

    #[test]
    fn concurrency_limiter_releases_on_drop() {
        let limiter = ConcurrencyLimiter::new(2);
        let a = limiter.try_enter(ip(1)).unwrap();
        let _b = limiter.try_enter(ip(1)).unwrap();
        assert!(limiter.try_enter(ip(1)).is_none());
        assert!(limiter.try_enter(ip(2)).is_some());
        drop(a);
        assert_eq!(limiter.current(ip(1)), 1);
        assert!(limiter.try_enter(ip(1)).is_some());
    }

    #[test]
    fn slots_are_capped_and_given_back() {
        let slots = Slots::new(2);
        let a = slots.try_take().unwrap();
        let _b = slots.try_take().unwrap();
        assert!(slots.try_take().is_none());
        assert_eq!(slots.used(), 2);
        drop(a);
        assert_eq!(slots.used(), 1);
        assert!(slots.try_take().is_some());

        // 0 only counts.
        let unlimited = Slots::new(0);
        let held: Vec<Slot> = (0..100).map(|_| unlimited.try_take().unwrap()).collect();
        assert_eq!(unlimited.used(), 100);
        drop(held);
        assert_eq!(unlimited.used(), 0);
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
}
