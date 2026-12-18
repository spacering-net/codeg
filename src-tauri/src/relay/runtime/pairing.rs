//! Which pairing secret is armed, and which connection won it (protocol
//! §9.3 step 4).
//!
//! Every online relay carries the same gate, and a Device tries several of
//! them at once, so more than one connection can present a valid msg1 for
//! the same secret. The first to [`PairingArbiter::claim`] it wins; the
//! secret is spent from then on, and any later connection that proves the
//! same secret is told it was superseded (4410) rather than that its
//! credential was wrong. The arbiter is only ever used under the runtime's
//! lock, which makes each claim atomic.

use std::collections::VecDeque;

use codeg_relay_proto::PairingSecret;

/// A spent secret still answers 4410 this long after it expired: a Device
/// that passed a relay's gate just before the deadline may finish its
/// handshake a little later.
const SPENT_GRACE_SECS: i64 = 60;
/// How many spent secrets are remembered.
const SPENT_KEEP: usize = 8;
/// A Device whose gate was accepted right before the deadline still gets
/// to finish its msg1.
const CLAIM_GRACE_SECS: i64 = 30;

struct Armed {
    generation: u64,
    secret: PairingSecret,
    exp: i64,
}

struct Spent {
    generation: u64,
    secret: PairingSecret,
    exp: i64,
}

/// A secret a msg1 may have been made with.
pub struct Candidate {
    pub generation: u64,
    pub psk: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
    /// This connection owns the secret: answer msg2.
    Won,
    /// Another connection owns it: close with 4410, no msg2.
    Superseded,
    /// Neither armed nor recently spent (expired, disarmed): close with 4401.
    Unknown,
}

#[derive(Default)]
pub struct PairingArbiter {
    next_generation: u64,
    armed: Option<Armed>,
    spent: VecDeque<Spent>,
}

impl PairingArbiter {
    /// Arms `secret` until `exp` (Unix seconds), replacing whatever was
    /// armed; a replaced secret that nobody won is forgotten. Returns the
    /// secret's generation.
    pub fn arm(&mut self, secret: PairingSecret, exp: i64) -> u64 {
        self.next_generation += 1;
        let generation = self.next_generation;
        self.armed = Some(Armed {
            generation,
            secret,
            exp,
        });
        generation
    }

    /// Forgets the armed secret, if any.
    pub fn disarm(&mut self) {
        self.armed = None;
    }

    /// The armed secret's generation, gate hash and expiry.
    pub fn armed(&self) -> Option<(u64, &PairingSecret, i64)> {
        self.armed
            .as_ref()
            .map(|armed| (armed.generation, &armed.secret, armed.exp))
    }

    /// The secrets a msg1 arriving `now` may prove, the armed one first.
    pub fn candidates(&mut self, now: i64) -> Vec<Candidate> {
        self.prune(now);
        let armed = self
            .armed
            .iter()
            .filter(|armed| now <= armed.exp + CLAIM_GRACE_SECS)
            .map(|armed| Candidate {
                generation: armed.generation,
                psk: armed.secret.psk(),
            });
        let spent = self.spent.iter().map(|spent| Candidate {
            generation: spent.generation,
            psk: spent.secret.psk(),
        });
        armed.chain(spent).collect()
    }

    /// One connection proved the secret of `generation` at `now`.
    pub fn claim(&mut self, generation: u64, now: i64) -> Claim {
        self.prune(now);
        if let Some(armed) = self.armed.take_if(|armed| armed.generation == generation) {
            if now > armed.exp + CLAIM_GRACE_SECS {
                return Claim::Unknown;
            }
            self.spent.push_front(Spent {
                generation: armed.generation,
                secret: armed.secret,
                exp: armed.exp,
            });
            self.spent.truncate(SPENT_KEEP);
            return Claim::Won;
        }
        if self
            .spent
            .iter()
            .any(|spent| spent.generation == generation)
        {
            Claim::Superseded
        } else {
            Claim::Unknown
        }
    }

    fn prune(&mut self, now: i64) {
        self.spent
            .retain(|spent| now <= spent.exp + SPENT_GRACE_SECS);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn one_claim_wins_and_the_rest_are_superseded() {
        let mut arbiter = PairingArbiter::default();
        let generation = arbiter.arm(PairingSecret::generate(), 1_000);
        assert_eq!(arbiter.claim(generation, 900), Claim::Won);
        assert_eq!(arbiter.claim(generation, 901), Claim::Superseded);
        assert!(arbiter.armed().is_none());
        // Still recognised, so the loser hears 4410 and not 4401.
        let candidates = arbiter.candidates(902);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].generation, generation);
    }

    #[test]
    fn a_rearmed_secret_does_not_revive_the_old_one() {
        let mut arbiter = PairingArbiter::default();
        let first = arbiter.arm(PairingSecret::generate(), 1_000);
        let second = arbiter.arm(PairingSecret::generate(), 1_300);
        assert_ne!(first, second);
        // Replaced without a winner: forgotten.
        assert_eq!(arbiter.claim(first, 900), Claim::Unknown);
        assert_eq!(arbiter.claim(second, 900), Claim::Won);
    }

    #[test]
    fn expired_secrets_are_neither_won_nor_offered() {
        let mut arbiter = PairingArbiter::default();
        let generation = arbiter.arm(PairingSecret::generate(), 1_000);
        assert!(arbiter.candidates(1_000 + CLAIM_GRACE_SECS + 1).is_empty());
        assert_eq!(
            arbiter.claim(generation, 1_000 + CLAIM_GRACE_SECS + 1),
            Claim::Unknown
        );

        let generation = arbiter.arm(PairingSecret::generate(), 2_000);
        assert_eq!(arbiter.claim(generation, 1_990), Claim::Won);
        assert_eq!(
            arbiter.claim(generation, 2_000 + SPENT_GRACE_SECS + 1),
            Claim::Unknown
        );
    }

    #[test]
    fn disarm_forgets_the_armed_secret() {
        let mut arbiter = PairingArbiter::default();
        let generation = arbiter.arm(PairingSecret::generate(), 1_000);
        arbiter.disarm();
        assert!(arbiter.candidates(900).is_empty());
        assert_eq!(arbiter.claim(generation, 900), Claim::Unknown);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_claims_have_exactly_one_winner() {
        let arbiter = Arc::new(Mutex::new(PairingArbiter::default()));
        let generation = arbiter
            .lock()
            .unwrap()
            .arm(PairingSecret::generate(), i64::MAX / 2);
        let tasks: Vec<_> = (0..32)
            .map(|_| {
                let arbiter = arbiter.clone();
                tokio::spawn(async move {
                    tokio::task::yield_now().await;
                    arbiter.lock().unwrap().claim(generation, 0)
                })
            })
            .collect();
        let mut outcomes = Vec::new();
        for task in tasks {
            outcomes.push(task.await.unwrap());
        }
        assert_eq!(outcomes.iter().filter(|c| **c == Claim::Won).count(), 1);
        assert_eq!(
            outcomes.iter().filter(|c| **c == Claim::Superseded).count(),
            31
        );
    }
}
