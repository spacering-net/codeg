//! A headless run's `--permissions` value. How a policy answers what the
//! agent asks is the app's `cli_run::policy`.

use serde::{Deserialize, Serialize};

/// The `--permissions` value of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionPolicy {
    /// Refuse every request, once (the default).
    Deny,
    /// Allow a request whose tool kind is `read` or `search`; refuse the rest.
    Reads,
    /// Allow every request, once.
    Allow,
    /// Refuse, then end the run as `permission_required` (exit 5).
    Fail,
    /// Answer nothing; leave the card to a person in the Codeg UI.
    Wait,
}

impl PermissionPolicy {
    pub const ALL: [Self; 5] = [Self::Deny, Self::Reads, Self::Allow, Self::Fail, Self::Wait];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Deny => "deny",
            Self::Reads => "reads",
            Self::Allow => "allow",
            Self::Fail => "fail",
            Self::Wait => "wait",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == value)
    }

    /// How much this policy lets through without a person: the only measure
    /// that decides whether a nested run may use it.
    fn breadth(self) -> u8 {
        match self {
            Self::Allow => 2,
            Self::Reads => 1,
            Self::Deny | Self::Fail | Self::Wait => 0,
        }
    }

    /// The policy a run nested under a run with `parent` actually gets: never
    /// wider than the parent's. A narrower or equally wide request is kept as
    /// asked (a `wait` under a `deny` stays `wait`).
    pub fn narrowed_to(self, parent: Self) -> Self {
        if self.breadth() > parent.breadth() {
            parent
        } else {
            self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every parent × request pair: a request is only ever changed when it is
    /// wider than its parent, and then to the parent.
    #[test]
    fn a_nested_policy_is_never_wider_than_its_parent() {
        for parent in PermissionPolicy::ALL {
            for requested in PermissionPolicy::ALL {
                let got = requested.narrowed_to(parent);
                if requested.breadth() > parent.breadth() {
                    assert_eq!(got, parent, "{requested:?} under {parent:?}");
                } else {
                    assert_eq!(got, requested, "{requested:?} under {parent:?}");
                }
                assert!(got.breadth() <= parent.breadth());
            }
        }
    }

    #[test]
    fn policies_round_trip_their_names() {
        for policy in PermissionPolicy::ALL {
            assert_eq!(PermissionPolicy::parse(policy.as_str()), Some(policy));
            assert_eq!(
                serde_json::to_value(policy).unwrap(),
                serde_json::json!(policy.as_str())
            );
        }
        assert_eq!(PermissionPolicy::parse("yolo"), None);
    }
}
