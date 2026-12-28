//! `plan_move`: how a move continues the conversation, a pure function of the
//! facts (§5B "Plans"). The menu, the card and the move itself all read this
//! one answer.

use codeg_protocol::agent::{
    AgentInstanceId, DestinationState, HandoffReason, Issuer, MoveFacts, MoveMethod, MovePlan,
    RefuseReason,
};

use crate::agents::catalog::Version;
use crate::models::agent::AgentType;

/// Kinds whose history is Codeg's own ACP transcript rather than a native
/// store (`codeg_history::parsers::build_agent_parser` reads them with
/// `AcpNativeParser`): there is nothing native to resume or copy.
/// COORDINATOR: a candidate for a catalog field.
pub fn history_is_codeg_transcript(kind: AgentType) -> bool {
    matches!(
        kind,
        AgentType::Custom(_)
            | AgentType::Trae
            | AgentType::CommandCode
            | AgentType::MiniMaxCode
    )
}

/// Kinds whose native files a `Transplant` knows how to copy.
pub fn transplant_supported(kind: AgentType) -> bool {
    matches!(kind, AgentType::ClaudeCode | AgentType::Codex | AgentType::Pi)
}

/// Kinds whose driver gives a new session the conversation as it was
/// (`OpenSession::history`).
pub(crate) fn takes_history(kind: AgentType) -> bool {
    kind == AgentType::Codex
}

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

/// The plan for moving a conversation on `source` to `target`, the first of
/// these that holds:
///
/// | Plan | When |
/// |---|---|
/// | `Refuse` | target not ready |
/// | `ResumeInGroup` | the session can go on ([`native`]) and both read one store |
/// | `Transplant` | it can go on, and its files can be copied |
/// | `FreshWithHistory` | it can't, the kind's driver takes a history, and it fits the model |
/// | `FreshWithHandoff` | otherwise |
///
/// A new session needs something to be given: with neither the session's files
/// nor a saved transcript the move is refused.
///
/// On the source it is on, the session is opened again; only a Codex one can't
/// always go on, where that source leads somewhere else since.
///
/// To another agent the session the conversation is in goes nowhere, and
/// `facts` are about the one it had with that agent before; `files_missing`
/// when there is none it can go back to:
///
/// | Plan | When |
/// |---|---|
/// | `Refuse` | target not ready, or no saved transcript |
/// | `ResumeWithHandoff` | the earlier session can go on, and the kind goes back to them |
/// | `FreshWithHistory` | the kind's driver takes a history, and it fits the model |
/// | `FreshWithHandoff` | otherwise |
///
/// Eligibility ([`super::move_eligibility`]) is checked on its own.
pub fn plan_move(
    source: &AgentInstanceId,
    target: &AgentInstanceId,
    facts: &MoveFacts,
) -> MovePlan {
    let refuse = |reason| MovePlan::Refuse { reason };
    let kind = target.kind();
    if !facts.target_ready {
        return refuse(RefuseReason::TargetNotReady);
    }
    if source.kind() != kind {
        let why = HandoffReason::OtherAgent;
        return if facts.nothing_saved {
            refuse(RefuseReason::NoHistory)
        } else if returns_to_sessions(kind) && native(kind, facts).is_ok() {
            MovePlan::ResumeWithHandoff { why }
        } else {
            fresh(kind, facts, why)
        };
    }
    if source == target && kind != AgentType::Codex {
        return MovePlan::ResumeInGroup;
    }
    match native(kind, facts) {
        Ok(plan) => plan,
        Err(_) if facts.nothing_saved => refuse(RefuseReason::NoHistory),
        Err(why) => fresh(kind, facts, why),
    }
}

/// A new session of `kind`, with as much as that takes.
fn fresh(kind: AgentType, facts: &MoveFacts, why: HandoffReason) -> MovePlan {
    match (takes_history(kind), facts.too_long) {
        (true, false) => MovePlan::FreshWithHistory { why },
        (true, true) => MovePlan::FreshWithHandoff {
            why: HandoffReason::TooLong,
        },
        (false, _) => MovePlan::FreshWithHandoff { why },
    }
}

/// How the agent's own session goes on under the target, or why it can't.
fn native(kind: AgentType, facts: &MoveFacts) -> Result<MovePlan, HandoffReason> {
    // Whether such an agent keeps its session at all, nobody knows.
    if history_is_codeg_transcript(kind) || facts.files_missing {
        return Err(HandoffReason::HistoryUnreadable);
    }
    // The copy there is the other conversation's.
    if facts.held_on_target {
        return Err(HandoffReason::DestinationDiffers);
    }
    // Only Codex sessions hold what no other account can read. Claude Code
    // leaves foreign thinking out itself, Pi, OpenCode and ZCode take a session
    // over to another provider.
    if kind == AgentType::Codex {
        match facts.issuer {
            Issuer::Same => {}
            Issuer::OtherLogin if !facts.compacted => {}
            Issuer::OtherLogin => return Err(HandoffReason::Compacted),
            Issuer::Other => return Err(HandoffReason::ProviderMismatch),
        }
    }
    if facts.same_history_group {
        return Ok(MovePlan::ResumeInGroup);
    }
    if !transplant_supported(kind) || target_too_old(facts) {
        return Err(HandoffReason::HistoryUnreadable);
    }
    if facts
        .destination_files
        .iter()
        .any(|file| file.state == DestinationState::Different)
    {
        return Err(HandoffReason::DestinationDiffers);
    }
    Ok(MovePlan::Transplant)
}

/// The next level down from `method` for a session its account couldn't go on
/// with; `None`: there is none.
pub(crate) fn below(kind: AgentType, method: MoveMethod) -> Option<MoveMethod> {
    match method {
        MoveMethod::FreshWithHandoff => None,
        MoveMethod::FreshWithHistory => Some(MoveMethod::FreshWithHandoff),
        _ if takes_history(kind) => Some(MoveMethod::FreshWithHistory),
        _ => Some(MoveMethod::FreshWithHandoff),
    }
}

/// The target's CLI is older than the one that wrote the session. An unknown
/// version on either side doesn't count against it.
fn target_too_old(facts: &MoveFacts) -> bool {
    let parse = |version: &Option<String>| version.as_deref().and_then(Version::parse);
    match (parse(&facts.session_written_by), parse(&facts.target_version)) {
        (Some(writer), Some(target)) => target < writer,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use codeg_protocol::agent::DestinationFile;

    use super::*;

    const NATIVE: [AgentType; 3] = [AgentType::ClaudeCode, AgentType::Codex, AgentType::Pi];
    const ISSUERS: [Issuer; 3] = [Issuer::Same, Issuer::OtherLogin, Issuer::Other];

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

    fn at(state: DestinationState) -> DestinationFile {
        DestinationFile {
            path: PathBuf::from(format!("/b/{state:?}.jsonl")),
            state,
        }
    }

    /// Another folder, where nothing is yet.
    fn elsewhere() -> MoveFacts {
        MoveFacts {
            same_history_group: false,
            issuer: Issuer::Same,
            compacted: false,
            session_written_by: Some("1.2.0".to_owned()),
            target_version: Some("1.2.0".to_owned()),
            destination_files: vec![at(DestinationState::Absent)],
            held_on_target: false,
            files_missing: false,
            nothing_saved: false,
            too_long: false,
            target_ready: true,
            native_file_changed: false,
        }
    }

    fn same_folder() -> MoveFacts {
        MoveFacts {
            same_history_group: true,
            destination_files: Vec::new(),
            ..elsewhere()
        }
    }

    fn full(why: HandoffReason) -> MovePlan {
        MovePlan::FreshWithHistory { why }
    }

    fn recent(why: HandoffReason) -> MovePlan {
        MovePlan::FreshWithHandoff { why }
    }

    /// One level below native: all of it for Codex, the latest for the others.
    fn one_down(kind: AgentType, why: HandoffReason) -> MovePlan {
        if kind == AgentType::Codex {
            full(why)
        } else {
            recent(why)
        }
    }

    fn refuse(reason: RefuseReason) -> MovePlan {
        MovePlan::Refuse { reason }
    }

    /// The source it is on leads somewhere else since.
    #[test]
    fn on_its_own_source_only_a_codex_session_may_not_go_on() {
        for kind in NATIVE {
            let (a, _) = ids(kind);
            for issuer in ISSUERS {
                let facts = MoveFacts {
                    issuer,
                    ..same_folder()
                };
                let goes_on = kind != AgentType::Codex || issuer != Issuer::Other;
                let expected = if goes_on {
                    MovePlan::ResumeInGroup
                } else {
                    full(HandoffReason::ProviderMismatch)
                };
                assert_eq!(plan_move(&a, &a, &facts), expected, "{kind} {issuer:?}");
            }
        }
        // What Codeg can't copy opens again all the same.
        let gemini = AgentInstanceId::default_for(AgentType::Gemini);
        assert_eq!(
            plan_move(&gemini, &gemini, &elsewhere()),
            MovePlan::ResumeInGroup
        );
    }

    #[test]
    fn refusals_for_every_native_kind() {
        for kind in NATIVE {
            let (a, b) = ids(kind);
            let not_ready = MoveFacts {
                target_ready: false,
                ..elsewhere()
            };
            for target in [b, AgentInstanceId::default_for(AgentType::Gemini)] {
                assert_eq!(
                    plan_move(&a, &target, &not_ready),
                    refuse(RefuseReason::TargetNotReady)
                );
            }
        }
    }

    /// The conversation never was with that agent before, or can't go back.
    #[test]
    fn another_agent_starts_with_as_much_as_it_takes() {
        let other = HandoffReason::OtherAgent;
        for (source, target, expected) in [
            (AgentType::ClaudeCode, AgentType::Codex, full(other)),
            (AgentType::Gemini, AgentType::Codex, full(other)),
            (AgentType::Codex, AgentType::ClaudeCode, recent(other)),
            (AgentType::ClaudeCode, AgentType::Pi, recent(other)),
            (AgentType::Pi, AgentType::OpenCode, recent(other)),
            (AgentType::OpenCode, AgentType::Gemini, recent(other)),
            (AgentType::ZCode, AgentType::ClaudeCode, recent(other)),
            (AgentType::ClaudeCode, AgentType::ZCode, recent(other)),
        ] {
            let source = AgentInstanceId::default_for(source);
            let target = AgentInstanceId::default_for(target);
            let gone = MoveFacts {
                files_missing: true,
                ..elsewhere()
            };
            assert_eq!(plan_move(&source, &target, &gone), expected, "{target}");
            let too_long = MoveFacts {
                too_long: true,
                ..gone.clone()
            };
            let cut = if target.kind() == AgentType::Codex {
                recent(HandoffReason::TooLong)
            } else {
                recent(other)
            };
            assert_eq!(plan_move(&source, &target, &too_long), cut, "{target}");
            let nothing = MoveFacts {
                nothing_saved: true,
                ..gone
            };
            assert_eq!(
                plan_move(&source, &target, &nothing),
                refuse(RefuseReason::NoHistory)
            );
        }
    }

    #[test]
    fn a_conversation_goes_back_to_the_session_it_had_with_an_agent() {
        let back = MovePlan::ResumeWithHandoff {
            why: HandoffReason::OtherAgent,
        };
        let from = |kind| {
            AgentInstanceId::default_for(match kind {
                AgentType::Codex => AgentType::ClaudeCode,
                _ => AgentType::Codex,
            })
        };
        for kind in [
            AgentType::ClaudeCode,
            AgentType::Codex,
            AgentType::Pi,
            AgentType::OpenCode,
            AgentType::ZCode,
        ] {
            let target = AgentInstanceId::default_for(kind);
            let source = from(kind);
            assert_eq!(plan_move(&source, &target, &same_folder()), back, "{kind}");
            let new = if kind == AgentType::Codex {
                full(HandoffReason::OtherAgent)
            } else {
                recent(HandoffReason::OtherAgent)
            };
            // Another conversation has it too.
            let shared = MoveFacts {
                held_on_target: true,
                ..same_folder()
            };
            assert_eq!(plan_move(&source, &target, &shared), new, "{kind}");
            // On another source of the agent, its files go along.
            let copied = if transplant_supported(kind) { &back } else { &new };
            assert_eq!(&plan_move(&source, &target, &elsewhere()), copied, "{kind}");
        }
        // What the Codex source can't read isn't gone back to.
        let foreign = MoveFacts {
            issuer: Issuer::Other,
            ..same_folder()
        };
        let codex = AgentInstanceId::default_for(AgentType::Codex);
        assert_eq!(
            plan_move(&from(AgentType::Codex), &codex, &foreign),
            full(HandoffReason::OtherAgent)
        );
        // The others start anew each time.
        for kind in [AgentType::Gemini, AgentType::Trae] {
            let target = AgentInstanceId::default_for(kind);
            assert_eq!(
                plan_move(&from(kind), &target, &same_folder()),
                recent(HandoffReason::OtherAgent)
            );
        }
    }

    #[test]
    fn claude_and_pi_go_on_natively_whoever_wrote_the_session() {
        for kind in [AgentType::ClaudeCode, AgentType::Pi, AgentType::OpenCode] {
            for issuer in ISSUERS {
                for compacted in [false, true] {
                    let here = MoveFacts {
                        issuer,
                        compacted,
                        ..same_folder()
                    };
                    assert_eq!(plan(kind, &here), MovePlan::ResumeInGroup);
                    if kind == AgentType::OpenCode {
                        continue;
                    }
                    let there = MoveFacts {
                        issuer,
                        compacted,
                        ..elsewhere()
                    };
                    assert_eq!(plan(kind, &there), MovePlan::Transplant);
                }
            }
        }
    }

    #[test]
    fn codex_goes_on_natively_only_where_its_history_can_be_read() {
        let natively = [
            (same_folder(), MovePlan::ResumeInGroup),
            (elsewhere(), MovePlan::Transplant),
        ];
        for (base, native) in natively {
            for (issuer, compacted, expected) in [
                (Issuer::Same, false, native.clone()),
                (Issuer::Same, true, native.clone()),
                (Issuer::OtherLogin, false, native.clone()),
                (Issuer::OtherLogin, true, full(HandoffReason::Compacted)),
                (Issuer::Other, false, full(HandoffReason::ProviderMismatch)),
                (Issuer::Other, true, full(HandoffReason::ProviderMismatch)),
            ] {
                let facts = MoveFacts {
                    issuer,
                    compacted,
                    ..base.clone()
                };
                assert_eq!(
                    plan(AgentType::Codex, &facts),
                    expected,
                    "{issuer:?}, compacted: {compacted}"
                );
            }
        }
    }

    #[test]
    fn a_history_too_long_for_the_model_is_recorded_as_the_latest() {
        let facts = MoveFacts {
            issuer: Issuer::Other,
            too_long: true,
            ..elsewhere()
        };
        assert_eq!(
            plan(AgentType::Codex, &facts),
            recent(HandoffReason::TooLong)
        );
        // Resumed, the CLI compacts it itself.
        let native = MoveFacts {
            issuer: Issuer::Same,
            ..facts
        };
        assert_eq!(plan(AgentType::Codex, &native), MovePlan::Transplant);
    }

    #[test]
    fn copies_that_are_there_already_are_no_conflict() {
        for kind in NATIVE {
            let known = MoveFacts {
                destination_files: vec![
                    at(DestinationState::Absent),
                    at(DestinationState::Identical),
                    at(DestinationState::Earlier),
                ],
                ..elsewhere()
            };
            assert_eq!(plan(kind, &known), MovePlan::Transplant);
            let differs = MoveFacts {
                destination_files: vec![
                    at(DestinationState::Earlier),
                    at(DestinationState::Different),
                ],
                ..elsewhere()
            };
            assert_eq!(
                plan(kind, &differs),
                one_down(kind, HandoffReason::DestinationDiffers)
            );
        }
    }

    #[test]
    fn what_keeps_a_session_from_going_on_costs_one_level() {
        for kind in NATIVE {
            let older = MoveFacts {
                session_written_by: Some("1.10.0".to_owned()),
                target_version: Some("1.9.9".to_owned()),
                ..elsewhere()
            };
            assert_eq!(
                plan(kind, &older),
                one_down(kind, HandoffReason::HistoryUnreadable)
            );
            let unknown_versions = MoveFacts {
                session_written_by: None,
                target_version: None,
                ..elsewhere()
            };
            assert_eq!(plan(kind, &unknown_versions), MovePlan::Transplant);
            for base in [same_folder(), elsewhere()] {
                let held = MoveFacts {
                    held_on_target: true,
                    ..base.clone()
                };
                assert_eq!(
                    plan(kind, &held),
                    one_down(kind, HandoffReason::DestinationDiffers)
                );
                let gone = MoveFacts {
                    files_missing: true,
                    ..base
                };
                assert_eq!(
                    plan(kind, &gone),
                    one_down(kind, HandoffReason::HistoryUnreadable)
                );
                let nothing = MoveFacts {
                    nothing_saved: true,
                    ..gone
                };
                assert_eq!(plan(kind, &nothing), refuse(RefuseReason::NoHistory));
            }
        }
    }

    #[test]
    fn other_kinds_go_on_natively_in_their_folder_only() {
        for kind in [AgentType::Gemini, AgentType::OpenCode, AgentType::ZCode] {
            assert_eq!(plan(kind, &same_folder()), MovePlan::ResumeInGroup);
            assert_eq!(
                plan(kind, &elsewhere()),
                recent(HandoffReason::HistoryUnreadable)
            );
            let held = MoveFacts {
                held_on_target: true,
                ..same_folder()
            };
            assert_eq!(plan(kind, &held), recent(HandoffReason::DestinationDiffers));
        }
    }

    #[test]
    fn a_history_only_codeg_keeps_goes_along_as_text() {
        for kind in [AgentType::Trae, AgentType::CommandCode, AgentType::MiniMaxCode] {
            for facts in [same_folder(), elsewhere()] {
                assert_eq!(
                    plan(kind, &facts),
                    recent(HandoffReason::HistoryUnreadable)
                );
            }
        }
    }

    #[test]
    fn a_refused_level_goes_down_one_at_a_time() {
        for native in [
            MoveMethod::ResumeInGroup,
            MoveMethod::Transplant,
            MoveMethod::ResumeWithHandoff,
        ] {
            assert_eq!(
                below(AgentType::Codex, native),
                Some(MoveMethod::FreshWithHistory)
            );
            assert_eq!(
                below(AgentType::ClaudeCode, native),
                Some(MoveMethod::FreshWithHandoff)
            );
        }
        assert_eq!(
            below(AgentType::Codex, MoveMethod::FreshWithHistory),
            Some(MoveMethod::FreshWithHandoff)
        );
        assert_eq!(below(AgentType::Codex, MoveMethod::FreshWithHandoff), None);
    }
}
