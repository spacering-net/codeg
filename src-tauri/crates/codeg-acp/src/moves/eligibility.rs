//! `move_eligibility`: the one rule that says whether a conversation can move
//! now, for manual and automatic moves alike (§5B "Eligibility", §5C
//! "Scope").

use codeg_protocol::agent::{Ineligible, MoveReason};

use super::runtime::LiveState;
use super::{is_manual, MoveOpts};

/// What the conversation's row says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RowFacts {
    /// A delegated child: its parent owns it.
    pub delegated_child: bool,
    /// "Stay on this account" (`instance_pinned`).
    pub pinned: bool,
    /// Archived: soft-deleted conversations (they have no archive of their
    /// own).
    pub archived: bool,
}

/// Everything eligibility looks at: the row and the live connection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConvState {
    pub row: RowFacts,
    pub live: LiveState,
}

/// Whether the conversation can move now.
///
/// - A usage limit never moves a pinned or archived conversation on its own.
/// - A manual move of a delegated child is refused (the parent owns it); a
///   usage-limit relay of the child's own turn is allowed.
/// - No turn other than the one the move is for may be running, and no
///   turn-scoped request may be open. Requests that outlive the turn are
///   withdrawn when the move happens; queued prompts are parked and follow.
/// - Running background work: a manual move asks first ("Stop background
///   work and move?", answered with `opts.stop_background`); an automatic one
///   stops it and reports it.
pub fn move_eligibility(state: &ConvState, opts: &MoveOpts) -> Result<(), Ineligible> {
    if opts.reason == MoveReason::UsageLimitAuto {
        if state.row.archived {
            return Err(Ineligible::Archived);
        }
        if state.row.pinned {
            return Err(Ineligible::Pinned);
        }
    }
    if opts.reason == MoveReason::Manual && state.row.delegated_child {
        return Err(Ineligible::DelegatedChild);
    }
    if let Some(running) = &state.live.running_turn {
        if opts.expected_turn.as_ref() != Some(running) {
            return Err(Ineligible::TurnRunning);
        }
    }
    if state.live.turn_requests > 0 {
        return Err(Ineligible::PendingRequests);
    }
    if !state.live.background_tasks.is_empty() && is_manual(opts.reason) && !opts.stop_background
    {
        return Err(Ineligible::BackgroundWork {
            tasks: state.live.background_tasks.clone(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{MoveActor, TurnId};

    use super::*;
    use crate::driver::TurnRef;

    fn turn(id: &str, attempt: u32) -> TurnRef {
        TurnRef {
            turn_id: TurnId::new(id),
            attempt,
        }
    }

    fn opts(reason: MoveReason) -> MoveOpts {
        MoveOpts {
            reason,
            actor: match reason {
                MoveReason::Manual | MoveReason::UsageLimitManual => MoveActor::Interactive,
                _ => MoveActor::Unattended,
            },
            ..MoveOpts::manual(false)
        }
    }

    const REASONS: [MoveReason; 4] = [
        MoveReason::Manual,
        MoveReason::UsageLimitAuto,
        MoveReason::UsageLimitManual,
        MoveReason::InstanceRemoved,
    ];

    #[test]
    fn an_idle_conversation_can_always_move() {
        for reason in REASONS {
            assert_eq!(move_eligibility(&ConvState::default(), &opts(reason)), Ok(()));
        }
    }

    #[test]
    fn a_running_turn_refuses_unless_it_is_the_failed_one() {
        let state = ConvState {
            live: LiveState {
                running_turn: Some(turn("t1", 1)),
                ..LiveState::default()
            },
            ..ConvState::default()
        };
        for reason in REASONS {
            assert_eq!(
                move_eligibility(&state, &opts(reason)),
                Err(Ineligible::TurnRunning)
            );
        }
        let relay = MoveOpts {
            expected_turn: Some(turn("t1", 1)),
            ..opts(MoveReason::UsageLimitAuto)
        };
        assert_eq!(move_eligibility(&state, &relay), Ok(()));
        let other_attempt = MoveOpts {
            expected_turn: Some(turn("t1", 2)),
            ..opts(MoveReason::UsageLimitAuto)
        };
        assert_eq!(
            move_eligibility(&state, &other_attempt),
            Err(Ineligible::TurnRunning)
        );
    }

    #[test]
    fn open_turn_requests_refuse_every_move() {
        let state = ConvState {
            live: LiveState {
                turn_requests: 1,
                ..LiveState::default()
            },
            ..ConvState::default()
        };
        for reason in REASONS {
            assert_eq!(
                move_eligibility(&state, &opts(reason)),
                Err(Ineligible::PendingRequests)
            );
        }
    }

    #[test]
    fn background_work_asks_a_person_and_is_stopped_otherwise() {
        let state = ConvState {
            live: LiveState {
                background_tasks: vec!["npm run dev".to_owned()],
                ..LiveState::default()
            },
            ..ConvState::default()
        };
        for reason in [MoveReason::Manual, MoveReason::UsageLimitManual] {
            assert_eq!(
                move_eligibility(&state, &opts(reason)),
                Err(Ineligible::BackgroundWork {
                    tasks: vec!["npm run dev".to_owned()]
                })
            );
            let agreed = MoveOpts {
                stop_background: true,
                ..opts(reason)
            };
            assert_eq!(move_eligibility(&state, &agreed), Ok(()));
        }
        for reason in [MoveReason::UsageLimitAuto, MoveReason::InstanceRemoved] {
            assert_eq!(move_eligibility(&state, &opts(reason)), Ok(()));
        }
    }

    #[test]
    fn a_delegated_child_moves_only_on_its_own_usage_limit() {
        let state = ConvState {
            row: RowFacts {
                delegated_child: true,
                ..RowFacts::default()
            },
            ..ConvState::default()
        };
        assert_eq!(
            move_eligibility(&state, &opts(MoveReason::Manual)),
            Err(Ineligible::DelegatedChild)
        );
        for reason in [
            MoveReason::UsageLimitAuto,
            MoveReason::UsageLimitManual,
            MoveReason::InstanceRemoved,
        ] {
            assert_eq!(move_eligibility(&state, &opts(reason)), Ok(()));
        }
    }

    #[test]
    fn pinned_and_archived_stop_only_the_automatic_relay() {
        for (row, refusal) in [
            (
                RowFacts {
                    pinned: true,
                    ..RowFacts::default()
                },
                Ineligible::Pinned,
            ),
            (
                RowFacts {
                    archived: true,
                    ..RowFacts::default()
                },
                Ineligible::Archived,
            ),
        ] {
            let state = ConvState {
                row,
                ..ConvState::default()
            };
            assert_eq!(
                move_eligibility(&state, &opts(MoveReason::UsageLimitAuto)),
                Err(refusal)
            );
            for reason in [
                MoveReason::Manual,
                MoveReason::UsageLimitManual,
                MoveReason::InstanceRemoved,
            ] {
                assert_eq!(move_eligibility(&state, &opts(reason)), Ok(()));
            }
        }
    }
}
