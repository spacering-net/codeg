//! Single use of SpaceRing pairing tickets on this relay (protocol §5): the
//! `jti` of every ticket that led to a `conn.open`, kept until the ticket
//! can no longer verify anyway (`exp` plus the clock skew allowance).
//!
//! An entry is never dropped before then, so nobody can push a ticket out
//! of the ledger by flooding it and replay it; a ledger holding its maximum
//! of unexpired entries refuses new account pairings instead, until some
//! expire.

use std::collections::{BTreeSet, HashSet};

pub(crate) struct JtiLedger {
    max: usize,
    jtis: HashSet<String>,
    /// `(until, jti)`, so expired entries come off the front.
    by_expiry: BTreeSet<(i64, String)>,
}

impl JtiLedger {
    pub fn new(max: usize) -> JtiLedger {
        JtiLedger {
            max,
            jtis: HashSet::new(),
            by_expiry: BTreeSet::new(),
        }
    }

    /// Drops the entries whose ticket expired for good by `now` (Unix s).
    pub fn prune(&mut self, now: i64) {
        while let Some(first) = self.by_expiry.first() {
            if first.0 > now {
                break;
            }
            if let Some((_, jti)) = self.by_expiry.pop_first() {
                self.jtis.remove(&jti);
            }
        }
    }

    /// Whether `jti` was used and its ticket could still verify at `now`.
    pub fn contains(&mut self, jti: &str, now: i64) -> bool {
        self.prune(now);
        self.jtis.contains(jti)
    }

    /// Whether the ledger holds its maximum of unexpired entries at `now`.
    pub fn is_full(&mut self, now: i64) -> bool {
        self.prune(now);
        self.jtis.len() >= self.max
    }

    /// Records `jti` as used until `until` (Unix s). The caller checked
    /// [`JtiLedger::contains`] and [`JtiLedger::is_full`] under the same
    /// lock, so this neither replaces an entry nor goes over the maximum.
    pub fn insert(&mut self, jti: &str, until: i64) {
        if self.jtis.insert(jti.to_owned()) {
            self.by_expiry.insert((until, jti.to_owned()));
        }
    }

    pub fn held(&self) -> usize {
        self.jtis.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ACCOUNT_TICKETS_MAX;

    #[test]
    fn entries_stay_until_their_ticket_expires() {
        let mut ledger = JtiLedger::new(4);
        ledger.insert("a", 100);
        ledger.insert("b", 50);
        assert!(ledger.contains("a", 49));
        assert!(ledger.contains("b", 49));
        // Gone once the ticket could no longer verify.
        assert!(!ledger.contains("b", 50));
        assert!(ledger.contains("a", 99));
        assert!(!ledger.contains("a", 100));
        assert_eq!(ledger.held(), 0);
    }

    #[test]
    fn a_full_ledger_evicts_nothing_unexpired() {
        let mut ledger = JtiLedger::new(ACCOUNT_TICKETS_MAX);
        for n in 0..ACCOUNT_TICKETS_MAX {
            assert!(!ledger.is_full(0));
            // The first entry expires first.
            ledger.insert(&format!("jti-{n}"), 1000 + n as i64);
        }
        assert!(ledger.is_full(0));
        assert!(ledger.is_full(999));
        // Every entry is still there, the oldest included.
        assert!(ledger.contains("jti-0", 999));
        assert_eq!(ledger.held(), ACCOUNT_TICKETS_MAX);
        // One expiry makes room for one more.
        assert!(!ledger.is_full(1000));
        assert!(!ledger.contains("jti-0", 1000));
        assert!(ledger.contains("jti-1", 1000));
        assert_eq!(ledger.held(), ACCOUNT_TICKETS_MAX - 1);
    }
}
