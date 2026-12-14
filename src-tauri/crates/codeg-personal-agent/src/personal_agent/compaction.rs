//! The personal agent's compaction rules: the pre-delivery decision, and the
//! streaks that pause auto-compaction on a session it cannot shrink.
//!
//! The reading, the threshold test and the command come from the kanban's
//! `work_task::compact` — the same feature, applied before every delivery
//! instead of before a resumed task round.

use serde::{Deserialize, Serialize};

use crate::work_task::compact;

/// What to do before a delivery.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PreDelivery {
    /// Send the compact command first. `forced` after a context overflow:
    /// then the reading and the pause do not count.
    Compact { forced: bool },
    /// Deliver right away, for this reason (shown on the status panel).
    Deliver(&'static str),
}

/// One occupancy reading, as the delivery check sees it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Reading {
    /// Share of the window in use, when the window's size is known.
    pub percent: Option<f64>,
    /// Tokens in the window, when only the count is known.
    pub used: Option<u64>,
}

impl Reading {
    pub fn percent_only(percent: Option<f64>) -> Self {
        Self { percent, used: None }
    }
}

/// Tokens in the window at which a session compacts when its share of the
/// window cannot be worked out.
///
/// The kanban's threshold is a share, and a share needs the window's size. A
/// file-parsed session of a model whose window codeg cannot name reports the
/// count but no size (a Claude Code transcript keeps the count, and the model
/// id alone names no window for anything but the families in
/// `parsers::infer_context_window_max_tokens`). Such a session used to read as
/// `usage_unknown` and never compact: the personal agent sat at 250–310k
/// tokens for a whole day, and every wake whose provider cache had gone cold
/// read all of it back at the miss price (measured: 264 977 in / 768
/// cache-read on one turn). 150k is still far more history than a delivery
/// needs.
///
/// It is a fallback, not an override: a known share always decides, so an
/// owner who sets the threshold themselves keeps exactly what they set.
pub const ABSOLUTE_COMPACT_TOKENS: u64 = 150_000;

/// Whether a reading is at or past the threshold — by its share of the window
/// when the window is known, else by the absolute cap.
fn trips(reading: Reading, threshold: i32) -> bool {
    match reading.percent {
        Some(percent) => compact::trips_threshold(percent, threshold),
        None => reading
            .used
            .is_some_and(|used| used >= ABSOLUTE_COMPACT_TOKENS),
    }
}

/// Decide whether the next delivery compacts first.
///
/// `skip_once` is set right after any compaction attempt — successful,
/// failed, refused or canceled — so the batch that was waiting for it goes
/// out next: a failed compaction must not hold the owner's message back
/// behind another attempt.
pub fn decide(
    forced: bool,
    threshold: i32,
    paused: bool,
    skip_once: bool,
    reading: Reading,
) -> PreDelivery {
    if skip_once {
        return PreDelivery::Deliver("skipped_after_attempt");
    }
    if forced {
        return PreDelivery::Compact { forced: true };
    }
    if threshold <= 0 {
        return PreDelivery::Deliver("disabled");
    }
    if paused {
        return PreDelivery::Deliver("paused");
    }
    if reading.percent.is_none() && reading.used.is_none() {
        return PreDelivery::Deliver("usage_unknown");
    }
    if trips(reading, threshold) {
        PreDelivery::Compact { forced: false }
    } else {
        PreDelivery::Deliver("below")
    }
}

/// Compactions in a row that did not help, per segment. Persisted with the
/// segment, so a restart does not reset the count.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Streaks {
    /// Auto-compactions in a row whose next normal turn still read at or
    /// above the threshold.
    #[serde(default)]
    pub ineffective: u32,
    /// Auto-compactions in a row that failed, were refused or were canceled.
    #[serde(default)]
    pub failures: u32,
    /// The last auto-compaction succeeded; judge it at the end of the next
    /// normal turn.
    #[serde(default)]
    pub judge_next_turn: bool,
}

/// How many unhelpful compactions in a row pause auto-compaction.
pub const PAUSE_AFTER: u32 = 2;

impl Streaks {
    /// Record how an auto-compaction ended. Returns whether to pause.
    pub fn after_compaction(&mut self, succeeded: bool) -> bool {
        if succeeded {
            self.failures = 0;
            self.judge_next_turn = true;
            false
        } else {
            self.failures += 1;
            self.judge_next_turn = false;
            self.failures >= PAUSE_AFTER
        }
    }

    /// Judge the last auto-compaction by the reading at the end of the first
    /// normal turn after it. Returns whether to pause. An unknown reading
    /// judges nothing.
    pub fn after_turn(&mut self, threshold: i32, reading: Reading) -> bool {
        if !self.judge_next_turn {
            return false;
        }
        if reading.percent.is_none() && reading.used.is_none() {
            return false;
        }
        self.judge_next_turn = false;
        if trips(reading, threshold) {
            self.ineffective += 1;
            self.ineffective >= PAUSE_AFTER
        } else {
            self.ineffective = 0;
            false
        }
    }

    /// A pause was lifted (by the owner, or a new segment): start over.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Whether an agent error reads as "the context is full". The adapters word
/// it differently, so this is a list of the phrasings seen in the wild; a miss
/// leaves the turn treated as an ordinary failure.
pub fn looks_like_context_overflow(message: &str, code: Option<&str>) -> bool {
    if matches!(code, Some("context_length_exceeded" | "context_overflow")) {
        return true;
    }
    let m = message.to_ascii_lowercase();
    [
        "prompt is too long",
        "context length",
        "context_length_exceeded",
        "maximum context",
        "context window",
        "too many tokens",
        "exceeds the context",
        "input is too long",
        "token limit",
    ]
    .iter()
    .any(|needle| m.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_decision_follows_the_kanban_threshold() {
        let p = Reading::percent_only;
        assert_eq!(
            decide(false, 70, false, false, p(Some(70.0))),
            PreDelivery::Compact { forced: false }
        );
        assert_eq!(decide(false, 70, false, false, p(Some(69.9))), PreDelivery::Deliver("below"));
        assert_eq!(decide(false, 0, false, false, p(Some(99.0))), PreDelivery::Deliver("disabled"));
        assert_eq!(decide(false, 70, true, false, p(Some(99.0))), PreDelivery::Deliver("paused"));
        assert_eq!(decide(false, 70, false, false, p(None)), PreDelivery::Deliver("usage_unknown"));
    }

    #[test]
    fn a_known_count_compacts_without_a_known_window() {
        // A session whose window codeg cannot name still reports its count;
        // leaving it below the cap alone keeps it from compacting on nothing.
        assert_eq!(
            decide(false, 20, false, false, Reading { percent: None, used: Some(149_999) }),
            PreDelivery::Deliver("below")
        );
        assert_eq!(
            decide(false, 20, false, false, Reading { percent: None, used: Some(150_000) }),
            PreDelivery::Compact { forced: false }
        );
        // A share that already trips still trips; a known share the owner set
        // is not overridden by the cap.
        assert_eq!(
            decide(false, 20, false, false, Reading { percent: Some(25.0), used: Some(60_000) }),
            PreDelivery::Compact { forced: false }
        );
        assert_eq!(
            decide(false, 20, false, false, Reading { percent: Some(5.0), used: Some(265_000) }),
            PreDelivery::Deliver("below")
        );
    }

    #[test]
    fn an_overflow_forces_one_compaction_past_the_pause() {
        assert_eq!(
            decide(true, 0, true, false, Reading::default()),
            PreDelivery::Compact { forced: true }
        );
        // …but never twice in a row: the batch waiting for it goes out next.
        assert_eq!(
            decide(true, 70, false, true, Reading::percent_only(Some(99.0))),
            PreDelivery::Deliver("skipped_after_attempt")
        );
    }

    #[test]
    fn two_failures_in_a_row_pause() {
        let mut s = Streaks::default();
        assert!(!s.after_compaction(false));
        assert!(s.after_compaction(false));
        // A success in between resets the count.
        let mut s = Streaks::default();
        assert!(!s.after_compaction(false));
        assert!(!s.after_compaction(true));
        assert!(!s.after_compaction(false));
    }

    #[test]
    fn two_ineffective_compactions_in_a_row_pause() {
        let p = Reading::percent_only;
        let mut s = Streaks::default();
        s.after_compaction(true);
        assert!(!s.after_turn(70, p(Some(80.0))));
        // Only the first normal turn after a compaction is judged.
        assert!(!s.after_turn(70, p(Some(95.0))));
        s.after_compaction(true);
        assert!(s.after_turn(70, p(Some(75.0))));
        // One that worked resets it.
        let mut s = Streaks::default();
        s.after_compaction(true);
        assert!(!s.after_turn(70, p(Some(80.0))));
        s.after_compaction(true);
        assert!(!s.after_turn(70, p(Some(30.0))));
        s.after_compaction(true);
        assert!(!s.after_turn(70, p(Some(80.0))));
        // An unknown reading judges nothing and waits for a known one.
        let mut s = Streaks::default();
        s.after_compaction(true);
        assert!(!s.after_turn(70, Reading::default()));
        assert!(s.judge_next_turn);
        // The absolute cap judges too, even with no share of the window.
        let mut s = Streaks::default();
        s.after_compaction(true);
        assert!(!s.after_turn(70, Reading { percent: None, used: Some(180_000) }));
        s.after_compaction(true);
        assert!(s.after_turn(70, Reading { percent: None, used: Some(180_000) }));
    }

    #[test]
    fn overflow_errors_are_recognized() {
        assert!(looks_like_context_overflow("Prompt is too long: 210000 tokens", None));
        assert!(looks_like_context_overflow("x", Some("context_length_exceeded")));
        assert!(looks_like_context_overflow(
            "This model's maximum context length is 128000 tokens",
            None
        ));
        assert!(!looks_like_context_overflow("rate limited", None));
    }
}
