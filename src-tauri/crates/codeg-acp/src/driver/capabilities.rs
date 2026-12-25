//! Effective `SessionCapabilities` (DESIGN §2.2): static (what the kind and
//! driver declare) ∩ negotiated (`initialize`) ∩ session-narrowed (what the
//! opened session reports), and the registration check that every declared
//! capability is implemented.

use codeg_protocol::agent::{
    ForkSupport, McpDelivery, PromptCapabilities, RewindSupport, SessionCapabilities, SteeringMode,
};

use super::AgentDriver;

/// A declared capability whose optional method the driver doesn't provide.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the driver declares `{capability}` but doesn't implement it")]
pub struct CapabilityError {
    pub capability: &'static str,
}

/// The capabilities both `earlier` and `later` allow. Ordered flags take the
/// lesser value and booleans AND. Two flags have no order:
/// - `mcp_delivery`: `none` on either side wins; otherwise `later` (the more
///   specific layer) decides.
/// - `approval_enforcement`: `later` decides.
pub fn intersect(
    earlier: &SessionCapabilities,
    later: &SessionCapabilities,
) -> SessionCapabilities {
    SessionCapabilities {
        fork: earlier.fork.min(later.fork),
        rewind: earlier.rewind.min(later.rewind),
        compact: earlier.compact && later.compact,
        steering: earlier.steering.min(later.steering),
        steering_accepts_attachments: earlier.steering_accepts_attachments
            && later.steering_accepts_attachments,
        goal: earlier.goal && later.goal,
        async_tasks: earlier.async_tasks && later.async_tasks,
        prompt: PromptCapabilities {
            image: earlier.prompt.image && later.prompt.image,
            audio: earlier.prompt.audio && later.prompt.audio,
            embedded_context: earlier.prompt.embedded_context && later.prompt.embedded_context,
        },
        mcp_delivery: if earlier.mcp_delivery == McpDelivery::None {
            McpDelivery::None
        } else {
            later.mcp_delivery
        },
        reads_own_mcp_config: earlier.reads_own_mcp_config && later.reads_own_mcp_config,
        own_titles: earlier.own_titles && later.own_titles,
        approval_enforcement: later.approval_enforcement,
        reports_rate_limits: earlier.reports_rate_limits && later.reports_rate_limits,
        context_usage: earlier.context_usage.min(later.context_usage),
        resumes_after_background_work: earlier.resumes_after_background_work
            && later.resumes_after_background_work,
        out_of_turn_activity: earlier.out_of_turn_activity && later.out_of_turn_activity,
    }
}

/// static ∩ negotiated ∩ session-narrowed. Before a session exists, pass
/// `None` for `session`.
pub fn effective(
    declared: &SessionCapabilities,
    negotiated: &SessionCapabilities,
    session: Option<&SessionCapabilities>,
) -> SessionCapabilities {
    let caps = intersect(declared, negotiated);
    match session {
        Some(session) => intersect(&caps, session),
        None => caps,
    }
}

/// The registration check: every capability in `declared` that gates an
/// optional method has that method.
pub fn check_implemented(
    declared: &SessionCapabilities,
    driver: &dyn AgentDriver,
) -> Result<(), CapabilityError> {
    let missing = [
        (
            "fork",
            declared.fork != ForkSupport::None && driver.forking().is_none(),
        ),
        (
            "rewind",
            declared.rewind != RewindSupport::None && driver.rewinding().is_none(),
        ),
        ("compact", declared.compact && driver.compacting().is_none()),
        (
            "steering",
            declared.steering == SteeringMode::Inject && driver.steering().is_none(),
        ),
        ("goal", declared.goal && driver.goals().is_none()),
        (
            "async_tasks",
            declared.async_tasks && driver.task_control().is_none(),
        ),
    ]
    .into_iter()
    .find(|&(_, absent)| absent);
    match missing {
        Some((capability, _)) => Err(CapabilityError { capability }),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::fake::{FakeDriver, FakeHost, FakeOptional};
    use crate::driver::Fence;
    use codeg_protocol::agent::{ApprovalEnforcement, ContextUsageSupport};

    fn full() -> SessionCapabilities {
        SessionCapabilities {
            fork: ForkSupport::Checkpoint,
            rewind: RewindSupport::Files,
            compact: true,
            steering: SteeringMode::Inject,
            steering_accepts_attachments: true,
            goal: true,
            async_tasks: true,
            prompt: PromptCapabilities {
                image: true,
                audio: true,
                embedded_context: true,
            },
            mcp_delivery: McpDelivery::Wire,
            reads_own_mcp_config: true,
            own_titles: true,
            approval_enforcement: ApprovalEnforcement::Agent,
            reports_rate_limits: true,
            context_usage: ContextUsageSupport::Report,
            resumes_after_background_work: true,
            out_of_turn_activity: true,
        }
    }

    #[test]
    fn intersecting_with_itself_changes_nothing() {
        assert_eq!(intersect(&full(), &full()), full());
    }

    #[test]
    fn intersecting_with_the_default_grants_nothing() {
        let none = SessionCapabilities::default();
        let met = intersect(&full(), &none);
        assert_eq!(met.fork, ForkSupport::None);
        assert_eq!(met.rewind, RewindSupport::None);
        assert_eq!(met.steering, SteeringMode::Queue);
        assert_eq!(met.context_usage, ContextUsageSupport::None);
        assert_eq!(met.mcp_delivery, McpDelivery::None);
        assert!(!met.compact && !met.goal && !met.prompt.image);
    }

    #[test]
    fn ordered_flags_take_the_lesser_value() {
        let narrowed = SessionCapabilities {
            fork: ForkSupport::Tip,
            rewind: RewindSupport::Conversation,
            context_usage: ContextUsageSupport::Estimate,
            ..full()
        };
        let met = effective(&full(), &full(), Some(&narrowed));
        assert_eq!(met.fork, ForkSupport::Tip);
        assert_eq!(met.rewind, RewindSupport::Conversation);
        assert_eq!(met.context_usage, ContextUsageSupport::Estimate);
        assert_eq!(effective(&full(), &narrowed, None), met);
    }

    #[test]
    fn mcp_delivery_none_wins_else_the_later_layer_decides() {
        let config_file = SessionCapabilities {
            mcp_delivery: McpDelivery::ConfigFile,
            ..full()
        };
        let none = SessionCapabilities {
            mcp_delivery: McpDelivery::None,
            ..full()
        };
        assert_eq!(
            intersect(&full(), &config_file).mcp_delivery,
            McpDelivery::ConfigFile
        );
        assert_eq!(intersect(&none, &config_file).mcp_delivery, McpDelivery::None);
        assert_eq!(intersect(&config_file, &none).mcp_delivery, McpDelivery::None);
    }

    #[test]
    fn approval_enforcement_follows_the_later_layer() {
        let codeg = SessionCapabilities {
            approval_enforcement: ApprovalEnforcement::Codeg,
            ..full()
        };
        assert_eq!(
            intersect(&full(), &codeg).approval_enforcement,
            ApprovalEnforcement::Codeg
        );
        assert_eq!(
            intersect(&codeg, &full()).approval_enforcement,
            ApprovalEnforcement::Agent
        );
    }

    #[test]
    fn every_declared_capability_must_be_implemented() {
        let host = FakeHost::new(Fence(1));
        let complete = FakeDriver::new(Fence(1), host.context());
        assert_eq!(check_implemented(&full(), &complete), Ok(()));

        let bare = FakeDriver::new(Fence(1), host.context()).with_optional(FakeOptional::NONE);
        assert_eq!(
            check_implemented(&SessionCapabilities::default(), &bare),
            Ok(())
        );

        let without = |turn_off: fn(&mut FakeOptional)| {
            let mut optional = FakeOptional::ALL;
            turn_off(&mut optional);
            optional
        };
        let cases = [
            ("fork", without(|o| o.forking = false)),
            ("rewind", without(|o| o.rewinding = false)),
            ("compact", without(|o| o.compacting = false)),
            ("steering", without(|o| o.steering = false)),
            ("goal", without(|o| o.goals = false)),
            ("async_tasks", without(|o| o.task_control = false)),
        ];
        for (capability, optional) in cases {
            let driver = FakeDriver::new(Fence(1), host.context()).with_optional(optional);
            assert_eq!(
                check_implemented(&full(), &driver),
                Err(CapabilityError { capability })
            );
        }

        // Declaring less is always fine; queue steering needs no `steer`.
        let queue_only = SessionCapabilities {
            steering: SteeringMode::Queue,
            ..SessionCapabilities::default()
        };
        assert_eq!(check_implemented(&queue_only, &bare), Ok(()));
    }

    #[test]
    fn missing_capability_json_reads_as_least_capable() {
        let read: SessionCapabilities =
            serde_json::from_value(serde_json::json!({ "compact": true })).unwrap();
        assert_eq!(
            read,
            SessionCapabilities {
                compact: true,
                ..SessionCapabilities::default()
            }
        );
    }
}
