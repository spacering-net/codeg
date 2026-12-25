//! Agent instances (DESIGN §5): one kind, several accounts.

use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};

use crate::models::agent::AgentType;

/// The longest instance slug, in bytes.
pub const MAX_INSTANCE_SLUG_LEN: usize = 40;

/// An instance id: `"<kind>"` for the kind's default instance (so every
/// stored `agent_type` value is already a valid id) and `"<kind>@<slug>"` for
/// an added one. `<kind>` is the [`AgentType`] wire form, which never contains
/// `@`. Serialized as that string.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AgentInstanceId {
    kind: AgentType,
    slug: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InstanceIdError {
    #[error("unknown agent kind {0:?}")]
    UnknownKind(String),
    #[error("invalid instance slug {0:?}: 1 to 40 of a-z, 0-9 and '-', not starting with '-'")]
    InvalidSlug(String),
}

impl AgentInstanceId {
    /// The kind's default instance.
    pub fn default_for(kind: AgentType) -> Self {
        Self { kind, slug: None }
    }

    /// An added instance of `kind`.
    pub fn new(kind: AgentType, slug: &str) -> Result<Self, InstanceIdError> {
        if !is_valid_instance_slug(slug) {
            return Err(InstanceIdError::InvalidSlug(slug.to_owned()));
        }
        Ok(Self {
            kind,
            slug: Some(slug.to_owned()),
        })
    }

    pub fn kind(&self) -> AgentType {
        self.kind
    }

    /// `None` for the default instance.
    pub fn slug(&self) -> Option<&str> {
        self.slug.as_deref()
    }

    pub fn is_default(&self) -> bool {
        self.slug.is_none()
    }
}

/// Lowercase ASCII letters, digits and `-`, 1 to [`MAX_INSTANCE_SLUG_LEN`]
/// bytes, not starting with `-`. Safe as a path component
/// (`agent-homes/<kind>@<slug>`).
pub fn is_valid_instance_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= MAX_INSTANCE_SLUG_LEN
        && !slug.starts_with('-')
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl fmt::Display for AgentInstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.kind.as_wire())?;
        if let Some(slug) = &self.slug {
            write!(f, "@{slug}")?;
        }
        Ok(())
    }
}

impl FromStr for AgentInstanceId {
    type Err = InstanceIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (kind, slug) = match s.split_once('@') {
            Some((kind, slug)) => (kind, Some(slug)),
            None => (s, None),
        };
        let kind = AgentType::from_wire(kind)
            .ok_or_else(|| InstanceIdError::UnknownKind(kind.to_owned()))?;
        match slug {
            Some(slug) => Self::new(kind, slug),
            None => Ok(Self::default_for(kind)),
        }
    }
}

impl Serialize for AgentInstanceId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for AgentInstanceId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = std::borrow::Cow::<'de, str>::deserialize(deserializer)?;
        raw.parse().map_err(de::Error::custom)
    }
}

/// An instance as lists and pickers show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceSummary {
    pub id: AgentInstanceId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enabled: bool,
    /// "Use as a backup account" for usage-limit switching (§5C).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub use_as_backup: bool,
    /// How an added instance keeps its account; absent for the default one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_mode: Option<AccountMode>,
    /// Set once deleted: the row stays as a tombstone, its id never reused,
    /// its conversations still readable (§5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_at: Option<DateTime<Utc>>,
}

/// The "add account" choices (§5, §5A); which ones a kind offers is catalog
/// data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountMode {
    /// Its own home directory.
    SeparateFolder,
    /// Shares history and settings with another instance (Codex shadow home,
    /// Pi shared session directory).
    ShareHistory,
    /// Same directory as another instance, different env / model provider.
    Preset,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_instance_is_the_bare_kind() {
        let id: AgentInstanceId = "claude_code".parse().unwrap();
        assert!(id.is_default());
        assert_eq!(id.kind(), AgentType::ClaudeCode);
        assert_eq!(id.to_string(), "claude_code");
        assert_eq!(id, AgentInstanceId::default_for(AgentType::ClaudeCode));
    }

    #[test]
    fn added_instance_round_trips() {
        let id: AgentInstanceId = "codex@work-2".parse().unwrap();
        assert_eq!(id.kind(), AgentType::Codex);
        assert_eq!(id.slug(), Some("work-2"));
        assert_eq!(id.to_string(), "codex@work-2");
        assert_eq!(
            serde_json::to_value(&id).unwrap(),
            serde_json::json!("codex@work-2")
        );
        let back: AgentInstanceId =
            serde_json::from_value(serde_json::json!("codex@work-2")).unwrap();
        assert_eq!(back, id);
    }

    #[test]
    fn custom_kinds_keep_their_wire_form() {
        let id: AgentInstanceId = "custom:my-agent@alt".parse().unwrap();
        assert_eq!(id.kind().custom_id(), Some("my-agent"));
        assert_eq!(id.to_string(), "custom:my-agent@alt");
    }

    #[test]
    fn bad_ids_are_refused() {
        assert!(matches!(
            "nope".parse::<AgentInstanceId>(),
            Err(InstanceIdError::UnknownKind(_))
        ));
        let too_long = "a".repeat(MAX_INSTANCE_SLUG_LEN + 1);
        for slug in ["", "-a", "A", "a b", "a@b", too_long.as_str()] {
            let raw = format!("pi@{slug}");
            assert!(
                matches!(
                    raw.parse::<AgentInstanceId>(),
                    Err(InstanceIdError::InvalidSlug(_))
                ),
                "{raw} should be refused"
            );
        }
        assert!(serde_json::from_value::<AgentInstanceId>(serde_json::json!("pi@")).is_err());
    }
}
