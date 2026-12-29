//! `move_eligibility`: the one rule that says whether a conversation can move
//! now, whoever moves it.

use codeg_protocol::agent::{Ineligible, MoveReason};

use super::runtime::LiveState;
use super::MoveOpts;

/// What the conversation's row says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RowFacts {
    /// A delegated child: its parent owns it.
    pub delegated_child: bool,
    /// "Don't switch this conversation automatically" (`instance_pinned`).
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
/// - The rules never move a pinned or archived conversation to another source.
/// - The menu doesn't move a delegated child: the parent owns it.
/// - No turn other than the one the move is for may be running, and no
///   turn-scoped request may be open. Requests that outlive the turn are
///   withdrawn when the move happens; queued prompts are parked and follow.
/// - Running background work refuses every move that isn't told to stop it
///   (`opts.stop_background`): a person is asked, the rules wait for it.
pub fn move_eligibility(state: &ConvState, opts: &MoveOpts) -> Result<(), Ineligible> {
    if matches!(opts.reason, MoveReason::Switched | MoveReason::WentBack) {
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
    if !state.live.background_tasks.is_empty() && !opts.stop_background {
        return Err(Ineligible::BackgroundWork {
            tasks: state.live.background_tasks.clone(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::TurnId;

    use super::*;
    use crate::driver::TurnRef;

    fn turn(id: &str, attempt: u32) -> TurnRef {
        TurnRef {
            turn_id: TurnId::new(id),
            attempt,
        }
    }

    fn opts(reason: MoveReason) -> MoveOpts {
        MoveOpts::new(reason)
    }

    /// The rules decide these two; the others a person, or what happened to
    /// the source it is on.
    const BY_THE_RULES: [MoveReason; 2] = [MoveReason::Switched, MoveReason::WentBack];
    const NOT_BY_THE_RULES: [MoveReason; 5] = [
        MoveReason::Manual,
        MoveReason::Answered,
        MoveReason::SourceChanged,
        MoveReason::HistoryRefused,
        MoveReason::Reopened,
    ];

    fn reasons() -> impl Iterator<Item = MoveReason> {
        BY_THE_RULES.into_iter().chain(NOT_BY_THE_RULES)
    }

    #[test]
    fn an_idle_conversation_can_always_move() {
        for reason in reasons() {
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
        for reason in reasons() {
            assert_eq!(
                move_eligibility(&state, &opts(reason)),
                Err(Ineligible::TurnRunning)
            );
        }
        let relay = MoveOpts {
            expected_turn: Some(turn("t1", 1)),
            ..opts(MoveReason::Switched)
        };
        assert_eq!(move_eligibility(&state, &relay), Ok(()));
        let other_attempt = MoveOpts {
            expected_turn: Some(turn("t1", 2)),
            ..opts(MoveReason::Switched)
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
        for reason in reasons() {
            assert_eq!(
                move_eligibility(&state, &opts(reason)),
                Err(Ineligible::PendingRequests)
            );
        }
    }

    #[test]
    fn background_work_refuses_until_someone_says_to_stop_it() {
        let state = ConvState {
            live: LiveState {
                background_tasks: vec!["npm run dev".to_owned()],
                ..LiveState::default()
            },
            ..ConvState::default()
        };
        for reason in reasons() {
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
    }

    #[test]
    fn a_delegated_child_has_no_menu() {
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
        for reason in reasons().filter(|reason| *reason != MoveReason::Manual) {
            assert_eq!(move_eligibility(&state, &opts(reason)), Ok(()));
        }
    }

    #[test]
    fn pinned_and_archived_stop_only_the_rules() {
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
            for reason in BY_THE_RULES {
                assert_eq!(move_eligibility(&state, &opts(reason)), Err(refusal.clone()));
            }
            for reason in NOT_BY_THE_RULES {
                assert_eq!(move_eligibility(&state, &opts(reason)), Ok(()));
            }
        }
    }
}
