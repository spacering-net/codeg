//! The opaque string identifiers the contract passes around.

use serde::{Deserialize, Serialize};
use std::fmt;

macro_rules! string_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }
    };
}

string_id!(
    /// An item's id: derived from (segment, the provider's stable reference)
    /// (DESIGN §2.3). Live sessions may use provisional ids; the reducer binds
    /// them to durable ones with [`crate::agent::AgentEvent::ItemRebind`].
    /// Upserts are idempotent by this id (§16.1).
    ItemId
);

string_id!(
    /// A logical turn's id, minted by the TurnController. One that goes on after
    /// its source stopped working is the same turn, with the next `attempt`.
    TurnId
);

string_id!(
    /// A request's identity: the protocol's own request id (Codex: JSON-RPC
    /// id + `approvalId`), never the tool item it concerns (§16.1).
    RequestId
);

string_id!(
    /// The unit of "same account" (§5, §5C): which credential a launch signs
    /// in with. The same value the `usage_limits` passive path keys reports by
    /// (`"<source>:<locator hash>"`). Never a secret, never an email.
    CredentialBinding
);
