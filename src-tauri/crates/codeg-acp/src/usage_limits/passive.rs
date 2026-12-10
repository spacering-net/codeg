//! Figures a running session reports about its own account (plan §7, §8):
//! claude-agent-acp relays Claude Code's `rate_limit_event` as
//! `_meta["_claude/rateLimit"]` on a `usage_update`, and adds the same record
//! as `rateLimit` to a prompt that failed with `errorKind: "rate_limit"`.

use chrono::{DateTime, Duration, Utc};

/// Rejections a report keeps, newest last.
pub const REJECTIONS_KEPT: usize = 8;

use super::model::{UsageFigures, UsageWindow};

/// Two readings of one window from the two channels differ in precision; a
/// different period is hours away (orca `claude-usage-window.ts`).
const SAME_PERIOD_TOLERANCE_SECS: i64 = 60;

/// Which report a session's figures go to, and the login it started with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassiveBinding {
    /// The agent the session runs, whose switch decides whether its figures
    /// are taken.
    pub agent: crate::models::agent::AgentType,
    pub report_id: String,
    /// The credential home (`CLAUDE_CONFIG_DIR` / `~/.claude`) this binding
    /// resolved at session start, checked against the target report so two
    /// isolated homes can never cross-contaminate figures or rejections.
    pub location_key: Option<String>,
    pub fingerprint: Option<String>,
}

/// Fold `incoming` into `figures`. Within one period usage only rises — a
/// lower reading is an idle session's stale snapshot — while a later reset is
/// a new period and is taken as it is. Returns whether anything changed.
pub fn merge_window(figures: &mut UsageFigures, incoming: UsageWindow, now: DateTime<Utc>) -> bool {
    let Some(known) = figures.windows.iter_mut().find(|w| w.id == incoming.id) else {
        figures.windows.push(incoming);
        return true;
    };
    if is_stale(known, &incoming, now) || *known == incoming {
        return false;
    }
    *known = incoming;
    true
}

fn is_stale(known: &UsageWindow, incoming: &UsageWindow, now: DateTime<Utc>) -> bool {
    let (Some(known_reset), Some(incoming_reset)) = (known.resets_at, incoming.resets_at) else {
        return false;
    };
    // The known period is over: anything newer stands.
    if known_reset <= now {
        return false;
    }
    let tolerance = Duration::seconds(SAME_PERIOD_TOLERANCE_SECS);
    if incoming_reset < known_reset - tolerance {
        return true;
    }
    let same_period = (incoming_reset - known_reset).abs() <= tolerance;
    same_period && incoming.used_percent < known.used_percent
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage_limits::model::WindowKind;

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).unwrap()
    }

    fn window(used: f64, reset: Option<i64>) -> UsageWindow {
        UsageWindow {
            id: "five_hour".into(),
            kind: WindowKind::Session,
            label: "Session".into(),
            scope_label: None,
            used_percent: used,
            resets_at: reset.map(at),
            duration_mins: Some(300),
            model_scope: Vec::new(),
        }
    }

    fn figures(windows: Vec<UsageWindow>) -> UsageFigures {
        UsageFigures {
            windows,
            ..UsageFigures::default()
        }
    }

    #[test]
    fn within_a_period_usage_only_rises() {
        let mut f = figures(vec![window(50.0, Some(3600))]);
        // Same period within the tolerance, higher: taken.
        assert!(merge_window(&mut f, window(60.0, Some(3630)), at(0)));
        assert_eq!(f.windows[0].used_percent, 60.0);
        // Same period, lower: an idle session's old figure, dropped.
        assert!(!merge_window(&mut f, window(40.0, Some(3600)), at(0)));
        assert_eq!(f.windows[0].used_percent, 60.0);
    }

    #[test]
    fn a_later_reset_is_a_new_period_and_an_earlier_one_is_stale() {
        let mut f = figures(vec![window(90.0, Some(3600))]);
        assert!(!merge_window(&mut f, window(95.0, Some(3600 - 600)), at(0)));
        assert!(merge_window(
            &mut f,
            window(3.0, Some(3600 + 5 * 3600)),
            at(0)
        ));
        assert_eq!(f.windows[0].used_percent, 3.0);
    }

    #[test]
    fn a_past_period_gives_way_and_new_windows_are_added() {
        let mut f = figures(vec![window(90.0, Some(10))]);
        assert!(merge_window(&mut f, window(1.0, Some(-100)), at(20)));
        let mut weekly = window(5.0, None);
        weekly.id = "weekly".into();
        assert!(merge_window(&mut f, weekly, at(20)));
        assert_eq!(f.windows.len(), 2);
    }
}
