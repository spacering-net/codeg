//! `plan_move`: how a move continues the conversation, a pure function of the
//! facts (§5B "Plans"). The menu, the card and the move itself all read this
//! one answer.

use codeg_protocol::agent::{
    AgentInstanceId, HandoffReason, Issuer, MoveFacts, MovePlan, RefuseReason,
};

use crate::models::agent::AgentType;

/// Kinds a conversation goes back to in the session it had there: what the
/// session holds is cut at the same item by the live reader and the history
/// one, so a new segment of it begins where the last one ended.
///
/// Only these are asked after a crash whether they have a message
/// ([`super::files::SentMessage`]): their records say when each was written.
/// Other kinds' parsers fill in a time of some other record or of the session
/// where a message has none, which proves nothing, so there the user is asked.
pub(super) fn returns_to_sessions(kind: AgentType) -> bool {
    matches!(
        kind,
        AgentType::ClaudeCode
            | AgentType::Codex
            | AgentType::Pi
            | AgentType::OpenCode
            | AgentType::ZCode
    )
}

/// The plan for moving a conversation on `source` to `target`: one rule for
/// every agent, and from one agent to another. A session goes on where it is known
/// that it can ([`goes_on`]), and nowhere else is it tried. The first of these that
/// holds:
///
/// | Plan | When |
/// |---|---|
/// | `Refuse` | target not ready |
/// | `ResumeInGroup` | the session goes on there |
/// | `CopyThenResume` | it would, were it in the target's folder; it can be copied there, and is to be |
/// | `Refuse` | no saved transcript: there is nothing to tell |
/// | `ResumeWithHandoff` | one the conversation was in before goes on there |
/// | `FreshWithHandoff` | otherwise |
///
/// A session is copied only where the user said so or it was before
/// ([`MoveFacts::keeps_all`]).
///
/// No session goes from one agent to another. On the source it is on the session
/// is opened again when there is nothing to tell.
///
/// Eligibility ([`super::move_eligibility`]) is checked on its own.
pub fn plan_move(
    source: &AgentInstanceId,
    target: &AgentInstanceId,
    facts: &MoveFacts,
) -> MovePlan {
    let refuse = |reason| MovePlan::Refuse { reason };
    if !facts.target_ready {
        return refuse(RefuseReason::TargetNotReady);
    }
    let why = match goes_on(facts) {
        _ if source.kind() != target.kind() => HandoffReason::OtherAgent,
        Ok(()) => return MovePlan::ResumeInGroup,
        Err(HandoffReason::OtherFolder) if facts.can_copy && facts.keeps_all => {
            return MovePlan::CopyThenResume
        }
        Err(why) => why,
    };
    if facts.nothing_saved {
        return if source == target {
            MovePlan::ResumeInGroup
        } else {
            refuse(RefuseReason::NoHistory)
        };
    }
    if facts.goes_back {
        MovePlan::ResumeWithHandoff { why }
    } else {
        MovePlan::FreshWithHandoff { why }
    }
}

/// Whether a session of the target's agent goes on under the target, or why not.
pub(super) fn goes_on(facts: &MoveFacts) -> Result<(), HandoffReason> {
    if !facts.same_history_group {
        return Err(HandoffReason::OtherFolder);
    }
    if facts.session_gone {
        return Err(HandoffReason::HistoryUnreadable);
    }
    if facts.held_on_target {
        return Err(HandoffReason::SessionTaken);
    }
    match facts.issuer {
        Issuer::Same => Ok(()),
        Issuer::OtherLogin if !facts.compacted => Ok(()),
        Issuer::OtherLogin => Err(HandoffReason::Compacted),
        Issuer::Other => Err(HandoffReason::ProviderMismatch),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(kind: AgentType) -> (AgentInstanceId, AgentInstanceId) {
        (
            AgentInstanceId::default_for(kind),
            AgentInstanceId::new(kind, "work").unwrap(),
        )
    }

    fn plan(kind: AgentType, facts: &MoveFacts) -> MovePlan {
        let (a, b) = ids(kind);
        plan_move(&a, &b, facts)
    }

    fn same_folder() -> MoveFacts {
        MoveFacts {
            same_history_group: true,
            issuer: Issuer::Same,
            compacted: false,
            held_on_target: false,
            session_gone: false,
            nothing_saved: false,
            goes_back: false,
            can_copy: false,
            keeps_all: false,
            target_ready: true,
            native_file_changed: false,
        }
    }

    fn elsewhere() -> MoveFacts {
        MoveFacts {
            same_history_group: false,
            ..same_folder()
        }
    }

    /// Everything that keeps a session from going on.
    fn in_the_way() -> Vec<(MoveFacts, HandoffReason)> {
        let here = same_folder();
        vec![
            (elsewhere(), HandoffReason::OtherFolder),
            (
                MoveFacts {
                    session_gone: true,
                    ..here.clone()
                },
                HandoffReason::HistoryUnreadable,
            ),
            (
                MoveFacts {
                    held_on_target: true,
                    ..here.clone()
                },
                HandoffReason::SessionTaken,
            ),
            (
                MoveFacts {
                    issuer: Issuer::Other,
                    ..here.clone()
                },
                HandoffReason::ProviderMismatch,
            ),
            (
                MoveFacts {
                    issuer: Issuer::OtherLogin,
                    compacted: true,
                    ..here
                },
                HandoffReason::Compacted,
            ),
        ]
    }

    fn told(why: HandoffReason) -> MovePlan {
        MovePlan::FreshWithHandoff { why }
    }

    fn refuse(reason: RefuseReason) -> MovePlan {
        MovePlan::Refuse { reason }
    }

    #[test]
    fn every_agent_goes_on_or_is_told_by_one_rule() {
        for kind in [
            AgentType::ClaudeCode,
            AgentType::Codex,
            AgentType::Pi,
            AgentType::OpenCode,
            AgentType::Gemini,
            AgentType::Trae,
            AgentType::CommandCode,
        ] {
            assert_eq!(plan(kind, &same_folder()), MovePlan::ResumeInGroup, "{kind}");
            for (facts, why) in in_the_way() {
                assert_eq!(plan(kind, &facts), told(why), "{kind}");
                let nothing = MoveFacts {
                    nothing_saved: true,
                    ..facts
                };
                assert_eq!(plan(kind, &nothing), refuse(RefuseReason::NoHistory), "{kind}");
            }
        }
    }

    #[test]
    fn a_session_another_login_can_read_goes_on() {
        for (issuer, compacted) in [
            (Issuer::Same, false),
            (Issuer::Same, true),
            (Issuer::OtherLogin, false),
        ] {
            let facts = MoveFacts {
                issuer,
                compacted,
                ..same_folder()
            };
            let expected = MovePlan::ResumeInGroup;
            assert_eq!(plan(AgentType::Codex, &facts), expected, "{issuer:?} {compacted}");
        }
    }

    /// The source it is on is something else since.
    #[test]
    fn on_its_own_source_a_session_with_nothing_saved_opens_again() {
        let (a, _) = ids(AgentType::Codex);
        assert_eq!(plan_move(&a, &a, &same_folder()), MovePlan::ResumeInGroup);
        for (facts, why) in in_the_way() {
            assert_eq!(plan_move(&a, &a, &facts), told(why));
            let nothing = MoveFacts {
                nothing_saved: true,
                ..facts
            };
            assert_eq!(plan_move(&a, &a, &nothing), MovePlan::ResumeInGroup);
        }
    }

    /// Only when both are so, and only for the folder's sake.
    #[test]
    fn a_session_is_copied_where_it_can_be_and_is_to_be() {
        let kind = AgentType::ClaudeCode;
        for (can_copy, keeps_all) in [(true, false), (false, true), (true, true)] {
            for goes_back in [false, true] {
                let facts = MoveFacts {
                    can_copy,
                    keeps_all,
                    goes_back,
                    ..elsewhere()
                };
                let why = HandoffReason::OtherFolder;
                let expected = match (can_copy && keeps_all, goes_back) {
                    (true, _) => MovePlan::CopyThenResume,
                    (false, true) => MovePlan::ResumeWithHandoff { why },
                    (false, false) => told(why),
                };
                assert_eq!(plan(kind, &facts), expected, "{facts:?}");
            }
        }
        let whole = |facts: MoveFacts| MoveFacts {
            can_copy: true,
            keeps_all: true,
            ..facts
        };
        assert_eq!(plan(kind, &whole(same_folder())), MovePlan::ResumeInGroup);
        for (facts, why) in in_the_way() {
            if why != HandoffReason::OtherFolder {
                assert_eq!(plan(kind, &whole(facts)), told(why));
            }
        }
        let codex = AgentInstanceId::default_for(AgentType::Codex);
        let claude = AgentInstanceId::default_for(kind);
        let elsewhere = whole(elsewhere());
        assert_eq!(
            plan_move(&codex, &claude, &elsewhere),
            told(HandoffReason::OtherAgent)
        );
    }

    #[test]
    fn a_target_that_isnt_ready_is_refused() {
        let not_ready = MoveFacts {
            target_ready: false,
            ..same_folder()
        };
        let (a, b) = ids(AgentType::ClaudeCode);
        for target in [&a, &b, &AgentInstanceId::default_for(AgentType::Gemini)] {
            assert_eq!(
                plan_move(&a, target, &not_ready),
                refuse(RefuseReason::TargetNotReady)
            );
        }
    }

    /// None of the sessions it left goes on there.
    #[test]
    fn any_other_agent_is_told_the_latest() {
        let latest = told(HandoffReason::OtherAgent);
        for (source, target) in [
            (AgentType::ClaudeCode, AgentType::Codex),
            (AgentType::Gemini, AgentType::Codex),
            (AgentType::Codex, AgentType::ClaudeCode),
            (AgentType::ClaudeCode, AgentType::Pi),
            (AgentType::Pi, AgentType::OpenCode),
            (AgentType::OpenCode, AgentType::Gemini),
            (AgentType::ZCode, AgentType::ClaudeCode),
            (AgentType::ClaudeCode, AgentType::ZCode),
        ] {
            let source = AgentInstanceId::default_for(source);
            let target = AgentInstanceId::default_for(target);
            for (facts, _) in in_the_way() {
                assert_eq!(plan_move(&source, &target, &facts), latest, "{target}");
                let nothing = MoveFacts {
                    nothing_saved: true,
                    ..facts
                };
                assert_eq!(
                    plan_move(&source, &target, &nothing),
                    refuse(RefuseReason::NoHistory)
                );
            }
        }
    }

    /// Whichever agent has it: one that had it before, or the same one where the
    /// session it is in doesn't go on.
    #[test]
    fn a_conversation_goes_back_to_a_session_it_left() {
        let (own, work) = ids(AgentType::Codex);
        let claude = AgentInstanceId::default_for(AgentType::ClaudeCode);
        let returns = |facts: MoveFacts| MoveFacts {
            goes_back: true,
            ..facts
        };
        for (facts, why) in in_the_way() {
            let facts = returns(facts);
            let back = MovePlan::ResumeWithHandoff { why };
            assert_eq!(plan_move(&own, &work, &facts), back);
            let back = MovePlan::ResumeWithHandoff {
                why: HandoffReason::OtherAgent,
            };
            assert_eq!(plan_move(&claude, &work, &facts), back);
        }
        // Not while the one it is in does.
        let here = returns(same_folder());
        assert_eq!(plan_move(&own, &work, &here), MovePlan::ResumeInGroup);
    }
}
