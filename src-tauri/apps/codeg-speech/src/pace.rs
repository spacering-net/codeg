//! How much audio to recognise in one go, and how often to look at what is
//! still being said.

use std::time::{Duration, Instant};

use codeg_protocol::speech::SAMPLE_RATE;

use crate::cut::Limits;

/// How long the engine takes for a second of audio.
///
/// The engine says nothing while it works on a piece, and codeg takes silence
/// for being stuck, so a machine too slow for full-length pieces gets shorter
/// ones. A timer that kept codeg calm would hide a real hang.
pub struct Speed {
    seconds_per_second: f64,
}

/// The most one piece should take, well within what codeg waits.
const PIECE_WORK_S: f64 = 8.0;
/// Pieces this long are the best a model gets: it was trained on up to 30 s.
const FULL_PIECE_S: f64 = 30.0;
/// Shorter ones cost accuracy.
const SHORT_PIECE_S: f64 = 8.0;

impl Speed {
    /// From how long the half second of silence took. What a run costs
    /// however short it is weighs double there, hence the other half.
    pub fn guess(warm_up: Duration) -> Self {
        Self {
            seconds_per_second: warm_up.as_secs_f64(),
        }
    }

    pub fn measured(&mut self, samples: usize, took: Duration) {
        // Too short to tell much.
        if samples >= 2 * SAMPLE_RATE {
            self.seconds_per_second = took.as_secs_f64() * SAMPLE_RATE as f64 / samples as f64;
        }
    }

    pub fn limits(&self) -> Limits {
        let seconds =
            (PIECE_WORK_S / self.seconds_per_second.max(1e-6)).clamp(SHORT_PIECE_S, FULL_PIECE_S);
        let samples = |seconds: f64| (seconds * SAMPLE_RATE as f64) as u64;
        Limits {
            pause: samples(seconds),
            anyway: samples(seconds * 4.0 / 3.0),
        }
    }
}

/// When to recognise the unfinished piece again: at most once a second, at
/// most half of the time, and not at all where that cannot keep up.
pub struct Previews {
    on: bool,
    due: Option<Instant>,
    slow: u8,
}

const EVERY: Duration = Duration::from_secs(1);

impl Previews {
    pub fn new(on: bool) -> Self {
        Self {
            on,
            due: None,
            slow: 0,
        }
    }

    pub fn on(&self) -> bool {
        self.on
    }

    /// `None`: with the next audio.
    pub fn due(&self) -> Option<Instant> {
        self.due
    }

    pub fn is_due(&self, now: Instant) -> bool {
        self.on && self.due.is_none_or(|due| due <= now)
    }

    /// Look again as soon as there is something.
    pub fn hurry(&mut self) {
        self.due = None;
    }

    pub fn ran(&mut self, samples: usize, started: Instant, took: Duration) {
        self.due = Some(started + EVERY.max(took * 2));
        let audio = Duration::from_secs_f64(samples as f64 / SAMPLE_RATE as f64);
        self.slow = if took > audio { self.slow + 1 } else { 0 };
        if self.slow >= 2 {
            self.on = false;
        }
    }

    pub fn stop(&mut self) {
        self.on = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: usize = SAMPLE_RATE;

    #[test]
    fn a_slow_machine_gets_shorter_pieces() {
        let mut speed = Speed::guess(Duration::from_millis(100));
        assert_eq!(speed.limits().pause, 30 * S as u64);
        assert_eq!(speed.limits().anyway, 40 * S as u64);
        speed.measured(4 * S, Duration::from_secs(2));
        assert_eq!(speed.limits().pause, 16 * S as u64);
        speed.measured(4 * S, Duration::from_secs(40));
        assert_eq!(speed.limits().pause, 8 * S as u64);
        // One word says nothing about the speed.
        speed.measured(S, Duration::from_millis(1));
        assert_eq!(speed.limits().pause, 8 * S as u64);
    }

    #[test]
    fn previews_keep_a_second_and_twice_their_cost_apart() {
        let start = Instant::now();
        let mut previews = Previews::new(true);
        assert!(previews.is_due(start));
        previews.ran(5 * S, start, Duration::from_millis(100));
        assert_eq!(previews.due(), Some(start + Duration::from_secs(1)));
        assert!(!previews.is_due(start + Duration::from_millis(900)));
        previews.ran(5 * S, start, Duration::from_millis(1500));
        assert_eq!(previews.due(), Some(start + Duration::from_secs(3)));
        previews.hurry();
        assert!(previews.is_due(start));
    }

    #[test]
    fn previews_end_after_two_slower_than_speech_in_a_row() {
        let start = Instant::now();
        let slow = Duration::from_secs(3);
        let mut previews = Previews::new(true);
        previews.ran(2 * S, start, slow);
        previews.ran(5 * S, start, slow);
        previews.ran(2 * S, start, slow);
        assert!(previews.on());
        previews.ran(2 * S, start, slow);
        assert!(!previews.on());
        assert!(!previews.is_due(start + Duration::from_secs(60)));
    }
}
