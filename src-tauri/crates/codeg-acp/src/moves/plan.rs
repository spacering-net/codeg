//! `plan_move`: how a move continues the conversation, a pure function of the
//! facts (§5B "Plans").

use codeg_protocol::agent::{
    AgentInstanceId, DestinationState, HandoffReason, MoveFacts, MovePlan, RefuseReason,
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
            | AgentType::ZCode
            | AgentType::Trae
            | AgentType::CommandCode
            | AgentType::MiniMaxCode
    )
}

/// Kinds whose native files a `Transplant` knows how to copy.
pub fn transplant_supported(kind: AgentType) -> bool {
    matches!(kind, AgentType::ClaudeCode | AgentType::Codex | AgentType::Pi)
}

/// The plan for moving a conversation on `source` to `target`:
///
/// | Plan | When |
/// |---|---|
/// | `Refuse` | another kind (this release), a Codeg-transcript kind, the same instance, target not ready, another history group for a kind with no transplant |
/// | `ResumeInGroup` | the same history group (Codex also needs the same `model_provider`) |
/// | `Transplant` | the provider matches, the target's CLI is at least the writer's, every destination is absent or identical |
/// | `FreshWithHandoff` | otherwise: provider mismatch, a differing destination, history the target can't read |
///
/// Eligibility ([`super::move_eligibility`]) is checked on its own.
pub fn plan_move(
    source: &AgentInstanceId,
    target: &AgentInstanceId,
    facts: &MoveFacts,
) -> MovePlan {
    let refuse = |reason| MovePlan::Refuse { reason };
    let fresh = |why| MovePlan::FreshWithHandoff { why };
    let kind = source.kind();
    if kind != target.kind() {
        return refuse(RefuseReason::DifferentKind);
    }
    if history_is_codeg_transcript(kind) {
        return refuse(RefuseReason::CodegTranscript);
    }
    if source == target {
        return refuse(RefuseReason::SameInstance);
    }
    if !facts.target_ready {
        return refuse(RefuseReason::TargetNotReady);
    }
    if facts.same_history_group {
        if kind == AgentType::Codex && !facts.provider_matches {
            return fresh(HandoffReason::ProviderMismatch);
        }
        return MovePlan::ResumeInGroup;
    }
    // Its sessions run over ACP, which no handoff goes through: refused here,
    // before the move closes anything.
    if !transplant_supported(kind) {
        return refuse(RefuseReason::Other);
    }
    if !facts.provider_matches {
        return fresh(HandoffReason::ProviderMismatch);
    }
    if target_too_old(facts) {
        return fresh(HandoffReason::HistoryUnreadable);
    }
    if facts
        .destination_files
        .iter()
        .any(|file| file.state == DestinationState::Different)
    {
        return fresh(HandoffReason::DestinationDiffers);
    }
    MovePlan::Transplant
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

    fn ids(kind: AgentType) -> (AgentInstanceId, AgentInstanceId) {
        (
            AgentInstanceId::default_for(kind),
            AgentInstanceId::new(kind, "work").unwrap(),
        )
    }

    fn transplantable() -> MoveFacts {
        MoveFacts {
            same_history_group: false,
            provider_matches: true,
            session_written_by: Some("1.2.0".to_owned()),
            target_version: Some("1.2.0".to_owned()),
            destination_files: vec![DestinationFile {
                path: PathBuf::from("/b/x.jsonl"),
                state: DestinationState::Absent,
            }],
            target_ready: true,
            native_file_changed: false,
        }
    }

    fn fresh(why: HandoffReason) -> MovePlan {
        MovePlan::FreshWithHandoff { why }
    }

    fn refuse(reason: RefuseReason) -> MovePlan {
        MovePlan::Refuse { reason }
    }

    #[test]
    fn refusals_for_every_native_kind() {
        for kind in NATIVE {
            let (a, b) = ids(kind);
            let facts = transplantable();
            assert_eq!(plan_move(&a, &a, &facts), refuse(RefuseReason::SameInstance));
            let not_ready = MoveFacts {
                target_ready: false,
                ..transplantable()
            };
            assert_eq!(
                plan_move(&a, &b, &not_ready),
                refuse(RefuseReason::TargetNotReady)
            );
            let other_kind = if kind == AgentType::Pi {
                AgentInstanceId::default_for(AgentType::Codex)
            } else {
                AgentInstanceId::default_for(AgentType::Pi)
            };
            assert_eq!(
                plan_move(&a, &other_kind, &facts),
                refuse(RefuseReason::DifferentKind)
            );
        }
    }

    #[test]
    fn codeg_transcript_kinds_are_refused() {
        for kind in [AgentType::ZCode, AgentType::Trae, AgentType::CommandCode] {
            let (a, b) = ids(kind);
            assert_eq!(
                plan_move(&a, &b, &transplantable()),
                refuse(RefuseReason::CodegTranscript)
            );
        }
    }

    #[test]
    fn the_same_group_resumes_natively() {
        for kind in NATIVE {
            let (a, b) = ids(kind);
            let facts = MoveFacts {
                same_history_group: true,
                ..transplantable()
            };
            assert_eq!(plan_move(&a, &b, &facts), MovePlan::ResumeInGroup);
        }
    }

    #[test]
    fn the_same_codex_group_also_needs_the_same_provider() {
        let mismatch = MoveFacts {
            same_history_group: true,
            provider_matches: false,
            ..transplantable()
        };
        let (a, b) = ids(AgentType::Codex);
        assert_eq!(
            plan_move(&a, &b, &mismatch),
            fresh(HandoffReason::ProviderMismatch)
        );
        for kind in [AgentType::ClaudeCode, AgentType::Pi] {
            let (a, b) = ids(kind);
            assert_eq!(plan_move(&a, &b, &mismatch), MovePlan::ResumeInGroup);
        }
    }

    #[test]
    fn another_group_transplants_when_everything_fits() {
        for kind in NATIVE {
            let (a, b) = ids(kind);
            assert_eq!(plan_move(&a, &b, &transplantable()), MovePlan::Transplant);
            let identical = MoveFacts {
                destination_files: vec![DestinationFile {
                    path: PathBuf::from("/b/x.jsonl"),
                    state: DestinationState::Identical,
                }],
                ..transplantable()
            };
            assert_eq!(plan_move(&a, &b, &identical), MovePlan::Transplant);
            let unknown_versions = MoveFacts {
                session_written_by: None,
                target_version: None,
                ..transplantable()
            };
            assert_eq!(plan_move(&a, &b, &unknown_versions), MovePlan::Transplant);
        }
    }

    #[test]
    fn another_group_starts_fresh_when_something_doesnt_fit() {
        for kind in NATIVE {
            let (a, b) = ids(kind);
            let provider = MoveFacts {
                provider_matches: false,
                ..transplantable()
            };
            assert_eq!(
                plan_move(&a, &b, &provider),
                fresh(HandoffReason::ProviderMismatch)
            );
            let older = MoveFacts {
                session_written_by: Some("1.10.0".to_owned()),
                target_version: Some("1.9.9".to_owned()),
                ..transplantable()
            };
            assert_eq!(
                plan_move(&a, &b, &older),
                fresh(HandoffReason::HistoryUnreadable)
            );
            let differs = MoveFacts {
                destination_files: vec![
                    DestinationFile {
                        path: PathBuf::from("/b/x.jsonl"),
                        state: DestinationState::Identical,
                    },
                    DestinationFile {
                        path: PathBuf::from("/b/y.jsonl"),
                        state: DestinationState::Different,
                    },
                ],
                ..transplantable()
            };
            assert_eq!(
                plan_move(&a, &b, &differs),
                fresh(HandoffReason::DestinationDiffers)
            );
        }
    }

    #[test]
    fn kinds_without_a_transplant_stay_in_their_group() {
        let (a, b) = ids(AgentType::Gemini);
        assert_eq!(
            plan_move(&a, &b, &transplantable()),
            refuse(RefuseReason::Other)
        );
        let grouped = MoveFacts {
            same_history_group: true,
            ..transplantable()
        };
        assert_eq!(plan_move(&a, &b, &grouped), MovePlan::ResumeInGroup);
    }
}
