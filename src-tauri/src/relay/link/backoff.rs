//! Waits between retries that many Hosts may make at the same moment (a
//! relay or SpaceRing coming back): exponential with "full jitter", so the
//! Hosts that failed together spread over the whole window instead of
//! retrying in step, and never sooner than a `Retry-After` the server named.

use std::time::Duration;

use rand::Rng;

/// A wait drawn uniformly from `0..=min(max, first · 2^attempt)`.
pub(crate) fn full_jitter(
    attempt: u32,
    first: Duration,
    max: Duration,
    rng: &mut impl Rng,
) -> Duration {
    let ceiling = first.saturating_mul(1u32 << attempt.min(16)).min(max);
    let ceiling_ms = u64::try_from(ceiling.as_millis()).unwrap_or(u64::MAX);
    Duration::from_millis(rng.gen_range(0..=ceiling_ms))
}

/// One retry schedule: each [`Backoff::next`] draws the next wait and widens
/// the window, up to `max`; [`Backoff::reset`] starts over (a success, or
/// an event that makes the next attempt likely to work).
#[derive(Debug, Clone)]
pub(crate) struct Backoff {
    first: Duration,
    max: Duration,
    attempt: u32,
}

impl Backoff {
    pub(crate) const fn new(first: Duration, max: Duration) -> Self {
        Backoff {
            first,
            max,
            attempt: 0,
        }
    }

    /// The next wait, never shorter than `floor` (a server's `Retry-After`).
    pub(crate) fn next(&mut self, floor: Option<Duration>) -> Duration {
        self.next_with(floor, &mut rand::thread_rng())
    }

    /// [`Backoff::next`] drawing from `rng`.
    pub(crate) fn next_with(&mut self, floor: Option<Duration>, rng: &mut impl Rng) -> Duration {
        let wait = full_jitter(self.attempt, self.first, self.max, rng);
        self.attempt = self.attempt.saturating_add(1);
        match floor {
            Some(floor) => wait.max(floor),
            None => wait,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.attempt = 0;
    }
}

#[cfg(test)]
mod tests {
    use rand::rngs::StdRng;
    use rand::SeedableRng;

    use super::*;

    const FIRST: Duration = Duration::from_secs(15);
    const MAX: Duration = Duration::from_secs(300);

    #[test]
    fn the_window_doubles_up_to_the_maximum() {
        let mut rng = StdRng::seed_from_u64(7);
        for _ in 0..200 {
            assert!(full_jitter(0, FIRST, MAX, &mut rng) <= FIRST);
            assert!(full_jitter(1, FIRST, MAX, &mut rng) <= FIRST * 2);
            assert!(full_jitter(3, FIRST, MAX, &mut rng) <= FIRST * 8);
            for attempt in [5, 6, 30, u32::MAX] {
                assert!(full_jitter(attempt, FIRST, MAX, &mut rng) <= MAX);
            }
        }
    }

    #[test]
    fn the_whole_window_is_used() {
        let mut rng = StdRng::seed_from_u64(11);
        let waits: Vec<Duration> = (0..400)
            .map(|_| full_jitter(4, FIRST, MAX, &mut rng))
            .collect();
        // Full jitter: from (nearly) nothing up to (nearly) the ceiling, not
        // only the upper half.
        assert!(waits.iter().any(|wait| *wait < Duration::from_secs(20)));
        assert!(waits.iter().any(|wait| *wait > Duration::from_secs(220)));
    }

    #[test]
    fn a_schedule_grows_resets_and_respects_retry_after() {
        let mut rng = StdRng::seed_from_u64(3);
        let mut backoff = Backoff::new(FIRST, MAX);
        for attempt in 0..12u32 {
            let ceiling = FIRST.saturating_mul(1 << attempt.min(16)).min(MAX);
            assert!(backoff.next_with(None, &mut rng) <= ceiling);
        }
        backoff.reset();
        assert!(backoff.next_with(None, &mut rng) <= FIRST);

        // A Retry-After longer than the window wins; a shorter one does not
        // shorten it.
        backoff.reset();
        let floor = Duration::from_secs(120);
        assert!(backoff.next_with(Some(floor), &mut rng) >= floor);
        let tiny = Duration::from_millis(1);
        for _ in 0..20 {
            assert!(backoff.next_with(Some(tiny), &mut rng) >= tiny);
        }
    }

    #[test]
    fn the_thread_rng_draws_stay_in_the_window() {
        let mut backoff = Backoff::new(Duration::from_secs(5), Duration::from_secs(60));
        assert!(backoff.next(None) <= Duration::from_secs(5));
        assert!(backoff.next(None) <= Duration::from_secs(10));
        assert!(backoff.next(Some(Duration::from_secs(90))) >= Duration::from_secs(90));
    }
}
