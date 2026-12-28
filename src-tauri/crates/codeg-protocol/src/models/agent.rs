use serde::{de::Error as _, Deserialize, Deserializer, Serialize, Serializer};
use std::borrow::Cow;
use std::fmt;
use std::sync::OnceLock;

/// Wire prefix marking a custom (user-registered) ACP agent. The full wire
/// form is `custom:<registry-id>`, e.g. `custom:goose`.
pub const CUSTOM_AGENT_WIRE_PREFIX: &str = "custom:";

/// Prefix of the registry id of an agent an **extension** contributes. The
/// whole id is `ext~<extension_id>~<agent_id>`, so the wire form is
/// `custom:ext~<extension_id>~<agent_id>`.
///
/// `~` is outside what [`is_valid_custom_agent_id`] accepts, so an id a user
/// typed, picked from the ACP registry or brought in through config sync can
/// never land in this namespace, and the two families cannot collide — no
/// migration of existing rows is needed.
pub const EXTENSION_AGENT_ID_PREFIX: &str = "ext~";

/// What separates the three parts of an extension agent id.
pub const EXTENSION_AGENT_ID_SEPARATOR: char = '~';

/// The longest id an [`AgentType::Custom`] carries, in bytes — a user's id and
/// an extension agent's whole `ext~…~…` id alike. The id is a directory name
/// (binary cache, ACP transcripts), so the bound is on the composed string.
pub const MAX_CUSTOM_AGENT_ID_LEN: usize = 64;

/// Which agent backs a conversation.
///
/// The twenty-one named variants are compile-time built-ins with hand-written
/// launch metadata (`acp::registry`). Most use a dedicated transcript parser;
/// TRAE CLI, Command Code and MiniMax Code use the Codeg-owned ACP transcript.
/// [`AgentType::Custom`] is the open end: a user-registered
/// ACP agent whose launch metadata lives in the database
/// (`acp::custom_registry`) and whose history comes from codeg's own ACP
/// transcript (`parsers::acp_native`) rather than an agent-specific store.
///
/// The `Custom` payload is an **interned** slug (`crate::intern`), not a
/// `String`, so this type stays `Copy` — it is passed by value through
/// hundreds of call sites and lives in `HashMap` keys, and making it non-`Copy`
/// would cascade across the crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AgentType {
    ClaudeCode,
    Codex,
    OpenCode,
    Gemini,
    OpenClaw,
    Cline,
    Hermes,
    CodeBuddy,
    KimiCode,
    Pi,
    Grok,
    Cursor,
    DeepSeek,
    Qoder,
    Antigravity,
    Kiro,
    ZCode,
    Trae,
    CommandCode,
    MiniMaxCode,
    Copilot,
    /// A user-registered ACP agent, identified by its ACP-registry id
    /// (interned). Ordered last so built-ins keep their relative order.
    Custom(&'static str),
}

/// The twenty-one compile-time agents, in declaration order. Does NOT include
/// custom agents — use the app's `acp::registry::all_acp_agents` for the live
/// set that includes them.
pub const BUILTIN_AGENT_TYPES: &[AgentType] = &[
    AgentType::ClaudeCode,
    AgentType::Codex,
    AgentType::OpenCode,
    AgentType::Gemini,
    AgentType::OpenClaw,
    AgentType::Cline,
    AgentType::Hermes,
    AgentType::CodeBuddy,
    AgentType::KimiCode,
    AgentType::Pi,
    AgentType::Grok,
    AgentType::Cursor,
    AgentType::DeepSeek,
    AgentType::Qoder,
    AgentType::Antigravity,
    AgentType::Kiro,
    AgentType::ZCode,
    AgentType::Trae,
    AgentType::CommandCode,
    AgentType::MiniMaxCode,
    AgentType::Copilot,
];

impl AgentType {
    /// True for a user-registered agent.
    pub fn is_custom(&self) -> bool {
        matches!(self, AgentType::Custom(_))
    }

    /// Whether Codeg owns this agent's history as an ACP transcript.
    pub fn uses_acp_transcript(&self) -> bool {
        matches!(
            self,
            AgentType::Custom(_)
                | AgentType::Trae
                | AgentType::CommandCode
                | AgentType::MiniMaxCode
        )
    }

    /// The custom agent's registry id, or `None` for a built-in.
    pub fn custom_id(&self) -> Option<&'static str> {
        match self {
            AgentType::Custom(id) => Some(id),
            _ => None,
        }
    }

    /// Build a custom agent type from a raw registry id, interning the slug.
    /// Returns `None` when the id is neither a valid user slug (see
    /// [`is_valid_custom_agent_id`]) nor an extension agent's id (see
    /// [`is_valid_extension_agent_id`]).
    ///
    /// This is the READ side: it turns an id that is already stored or already
    /// on the wire back into a type, so it takes both families. Whatever
    /// decides that a user may *register* an id — the settings form, config
    /// sync — checks [`is_valid_custom_agent_id`] (or builds through
    /// [`Self::user_custom`]) instead, which keeps the `ext~` namespace out of
    /// the user's hands.
    pub fn custom(id: &str) -> Option<Self> {
        if !is_valid_custom_agent_id(id) && !is_valid_extension_agent_id(id) {
            return None;
        }
        Some(AgentType::Custom(crate::intern::intern(id)))
    }

    /// [`Self::custom`] for an id a USER registered: `None` for anything
    /// outside [`is_valid_custom_agent_id`], the extension namespace included.
    /// For the surfaces that list or edit the user's own definitions, where a
    /// stored row in the reserved format is an invalid row and must not be
    /// read as an extension agent's identity.
    pub fn user_custom(id: &str) -> Option<Self> {
        if !is_valid_custom_agent_id(id) {
            return None;
        }
        Some(AgentType::Custom(crate::intern::intern(id)))
    }

    /// The type of the agent `agent_id` that the extension `extension_id`
    /// contributes (`ext~<extension_id>~<agent_id>`). `None` when either part
    /// is malformed or the composed id is longer than
    /// [`MAX_CUSTOM_AGENT_ID_LEN`].
    pub fn extension(extension_id: &str, agent_id: &str) -> Option<Self> {
        let id = format_extension_agent_id(extension_id, agent_id)?;
        Some(AgentType::Custom(crate::intern::intern(&id)))
    }

    /// The owning extension and the agent's id inside it, when this is an
    /// extension's agent; `None` for a built-in and for a user's custom agent.
    pub fn extension_agent(&self) -> Option<ExtensionAgentIdParts<'static>> {
        match *self {
            AgentType::Custom(id) => parse_extension_agent_id(id),
            _ => None,
        }
    }

    /// True for an agent an extension contributes.
    pub fn is_extension_agent(&self) -> bool {
        self.extension_agent().is_some()
    }

    /// Stable wire/storage representation. Built-ins keep their historical
    /// snake_case names (this is what is already persisted in
    /// `conversation.agent_type` and `agent_setting.agent_type`); custom
    /// agents serialize as `custom:<id>`.
    pub fn as_wire(&self) -> Cow<'static, str> {
        match self {
            AgentType::ClaudeCode => Cow::Borrowed("claude_code"),
            AgentType::Codex => Cow::Borrowed("codex"),
            AgentType::OpenCode => Cow::Borrowed("open_code"),
            AgentType::Gemini => Cow::Borrowed("gemini"),
            AgentType::OpenClaw => Cow::Borrowed("open_claw"),
            AgentType::Cline => Cow::Borrowed("cline"),
            AgentType::Hermes => Cow::Borrowed("hermes"),
            AgentType::CodeBuddy => Cow::Borrowed("code_buddy"),
            AgentType::KimiCode => Cow::Borrowed("kimi_code"),
            AgentType::Pi => Cow::Borrowed("pi"),
            AgentType::Grok => Cow::Borrowed("grok"),
            AgentType::Cursor => Cow::Borrowed("cursor"),
            AgentType::DeepSeek => Cow::Borrowed("deepseek"),
            AgentType::Qoder => Cow::Borrowed("qoder"),
            AgentType::Antigravity => Cow::Borrowed("antigravity"),
            AgentType::Kiro => Cow::Borrowed("kiro"),
            AgentType::ZCode => Cow::Borrowed("zcode"),
            AgentType::Trae => Cow::Borrowed("trae"),
            AgentType::CommandCode => Cow::Borrowed("command_code"),
            AgentType::MiniMaxCode => Cow::Borrowed("minimax_code"),
            AgentType::Copilot => Cow::Borrowed("copilot"),
            AgentType::Custom(id) => Cow::Owned(format!("{CUSTOM_AGENT_WIRE_PREFIX}{id}")),
        }
    }

    /// Parse the wire/storage representation produced by [`Self::as_wire`].
    /// Unknown built-in names and malformed `custom:` slugs yield `None`.
    pub fn from_wire(s: &str) -> Option<Self> {
        match s {
            "claude_code" => Some(AgentType::ClaudeCode),
            "codex" => Some(AgentType::Codex),
            "open_code" => Some(AgentType::OpenCode),
            "gemini" => Some(AgentType::Gemini),
            "open_claw" => Some(AgentType::OpenClaw),
            "cline" => Some(AgentType::Cline),
            "hermes" => Some(AgentType::Hermes),
            "code_buddy" => Some(AgentType::CodeBuddy),
            "kimi_code" => Some(AgentType::KimiCode),
            "pi" => Some(AgentType::Pi),
            "grok" => Some(AgentType::Grok),
            "cursor" => Some(AgentType::Cursor),
            "deepseek" => Some(AgentType::DeepSeek),
            "qoder" => Some(AgentType::Qoder),
            "antigravity" => Some(AgentType::Antigravity),
            "kiro" => Some(AgentType::Kiro),
            "zcode" => Some(AgentType::ZCode),
            "trae" => Some(AgentType::Trae),
            "command_code" => Some(AgentType::CommandCode),
            "minimax_code" => Some(AgentType::MiniMaxCode),
            "copilot" => Some(AgentType::Copilot),
            other => other
                .strip_prefix(CUSTOM_AGENT_WIRE_PREFIX)
                .and_then(AgentType::custom),
        }
    }
}

/// Whether `id` is usable as a **user's** custom-agent registry id.
///
/// This is the rule for ids a user registers or imports. It deliberately does
/// not accept an extension agent's `ext~…~…` id (see
/// [`is_valid_extension_agent_id`]): `~` is not in the character set, which is
/// what reserves that namespace.
///
/// The id is chosen by the user (or copied from the ACP registry) and is then
/// used as a **filesystem path component** for the binary cache and the ACP
/// transcript store, and embedded in the `custom:<id>` wire form. Keep it to a
/// conservative slug so it can never escape a directory, collide with the
/// wire-form separator, or shadow a built-in name.
/// ZCode keeps its formerly valid custom ids for persisted registrations:
/// its builtin registry id is codeg-zcode-acp, keeping registration, launch
/// caches and ACP transcript directories distinct from the old custom ids.
/// TRAE CLI follows the same rule: before it was built in, the only way to run
/// it was a hand-registered custom agent under an id of the user's choosing
/// (`trae`, `traecli`, …), so those ids stay valid and the built-in's registry
/// id is codeg-trae-cli. Command Code is the same case: it is not in the ACP
/// registry either, so a hand-registered `command-code`, `commandcode`, … keeps
/// its id, and the built-in's registry id is codeg-command-code. GitHub Copilot
/// could be added from the ACP registry (`github-copilot-cli`) or by hand
/// (`copilot`, …): those ids stay valid too, and the built-in's registry id is
/// codeg-copilot.
pub fn is_valid_custom_agent_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        // A leading dot would produce a hidden directory (and `.`/`..` would
        // escape one); reject the whole class rather than special-case it.
        && !id.starts_with('.')
        // Must not collide with a built-in wire name, or `from_wire` would be
        // ambiguous and the custom agent could shadow a real one.
        && !matches!(
            id,
            "claude_code"
                | "codex"
                | "open_code"
                | "gemini"
                | "open_claw"
                | "cline"
                | "hermes"
                | "code_buddy"
                | "kimi_code"
                | "pi"
                | "grok"
                | "cursor"
                | "deepseek"
                | "qoder"
                | "antigravity"
                | "kiro"
        )
}

/// The two parts of an extension agent's id, `ext~<extension_id>~<agent_id>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ExtensionAgentIdParts<'a> {
    /// The owning extension's manifest id, `<publisher>.<name>`.
    pub extension_id: &'a str,
    /// The agent's id inside that extension's `contributes.agents`.
    pub agent_id: &'a str,
}

/// Whether `id` sits in the namespace reserved for extension agents, well
/// formed or not. A user's definition stored under such an id is an invalid
/// row: it is not listed, not launched, and not read as an extension agent's
/// identity.
pub fn is_reserved_extension_agent_id(id: &str) -> bool {
    id.starts_with(EXTENSION_AGENT_ID_PREFIX)
}

/// One segment of an extension's manifest id: lowercase letters, digits and
/// hyphens, at least one.
fn is_extension_id_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Whether `extension_id` has the shape of an extension's manifest id:
/// `<publisher>.<name>`, exactly two segments of lowercase letters, digits and
/// hyphens. Only the shape — this crate sits below the one that owns the
/// manifest, whose own id type may ask for more.
pub fn is_extension_manifest_id_shape(extension_id: &str) -> bool {
    match extension_id.split_once('.') {
        Some((publisher, name)) => {
            is_extension_id_segment(publisher) && is_extension_id_segment(name)
        }
        None => false,
    }
}

/// Whether `agent_id` is usable as the last part of an extension agent's id:
/// the character set a user's id has (so it stays one safe path component and
/// cannot contain the `~` separator), without the built-in-name exclusions —
/// behind the `ext~` prefix nothing can shadow a built-in.
pub fn is_valid_extension_agent_local_id(agent_id: &str) -> bool {
    !agent_id.is_empty()
        && agent_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        && !agent_id.starts_with('.')
}

/// Split an extension agent's id into its parts. `None` unless `id` is exactly
/// `ext~<extension_id>~<agent_id>` with both parts well formed and the whole
/// id at most [`MAX_CUSTOM_AGENT_ID_LEN`] bytes.
pub fn parse_extension_agent_id(id: &str) -> Option<ExtensionAgentIdParts<'_>> {
    if id.len() > MAX_CUSTOM_AGENT_ID_LEN {
        return None;
    }
    let rest = id.strip_prefix(EXTENSION_AGENT_ID_PREFIX)?;
    // The first separator ends the extension id; a second one would land in
    // `agent_id`, whose character set has no `~`, and is refused there.
    let (extension_id, agent_id) = rest.split_once(EXTENSION_AGENT_ID_SEPARATOR)?;
    if !is_extension_manifest_id_shape(extension_id) || !is_valid_extension_agent_local_id(agent_id)
    {
        return None;
    }
    Some(ExtensionAgentIdParts {
        extension_id,
        agent_id,
    })
}

/// Whether `id` is a well-formed extension agent id. The counterpart of
/// [`is_valid_custom_agent_id`] for the reserved namespace; an
/// [`AgentType::Custom`] carries an id that passes one of the two.
pub fn is_valid_extension_agent_id(id: &str) -> bool {
    parse_extension_agent_id(id).is_some()
}

/// Compose `ext~<extension_id>~<agent_id>`. `None` when either part is
/// malformed or the result is longer than [`MAX_CUSTOM_AGENT_ID_LEN`] — the
/// check a manifest's agent declarations must pass before install.
pub fn format_extension_agent_id(extension_id: &str, agent_id: &str) -> Option<String> {
    let id = format!(
        "{EXTENSION_AGENT_ID_PREFIX}{extension_id}{EXTENSION_AGENT_ID_SEPARATOR}{agent_id}"
    );
    is_valid_extension_agent_id(&id).then_some(id)
}

impl Serialize for AgentType {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.as_wire())
    }
}

impl<'de> Deserialize<'de> for AgentType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Cow::<'de, str>::deserialize(deserializer)?;
        AgentType::from_wire(&raw)
            .ok_or_else(|| D::Error::custom(format!("unknown agent type: {raw}")))
    }
}

/// Where a custom agent's display name comes from: the app's custom-agent
/// registry (`acp::custom_registry::display_name`), which lives in the app
/// and is set by it ([`set_display_name_resolver`]) when it loads the
/// registry. Unset, a custom agent displays as its raw id.
static DISPLAY_NAME_RESOLVER: OnceLock<fn(&str) -> Option<&'static str>> = OnceLock::new();

/// Tell [`AgentType`]'s `Display` where a custom agent's name is looked up.
/// The first call wins; later ones are ignored (there is one registry per
/// process).
pub fn set_display_name_resolver(resolve: fn(&str) -> Option<&'static str>) {
    let _ = DISPLAY_NAME_RESOLVER.set(resolve);
}

/// Where an extension agent's display name comes from: the extensions' agent
/// catalog, which lives above this crate. Unset — and whenever it answers
/// `None`, as it does for an extension that is no longer active — an extension
/// agent displays the way any custom agent without a registry entry does.
static EXTENSION_AGENT_DISPLAY_NAME_RESOLVER: OnceLock<fn(&str) -> Option<String>> =
    OnceLock::new();

/// Tell [`AgentType`]'s `Display` where an extension agent's name is looked
/// up. It is asked only for ids in the reserved namespace
/// ([`is_reserved_extension_agent_id`]), with the whole id. The first call
/// wins; later ones are ignored.
///
/// The resolver runs inside `Display::fmt`, on whatever thread formats the
/// agent: it must not block and must not take a lock that a caller formatting
/// an agent could be holding.
pub fn set_extension_agent_display_name_resolver(resolve: fn(&str) -> Option<String>) {
    let _ = EXTENSION_AGENT_DISPLAY_NAME_RESOLVER.set(resolve);
}

impl fmt::Display for AgentType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AgentType::ClaudeCode => write!(f, "Claude Code"),
            AgentType::Codex => write!(f, "Codex CLI"),
            AgentType::OpenCode => write!(f, "OpenCode"),
            AgentType::Gemini => write!(f, "Gemini CLI"),
            AgentType::OpenClaw => write!(f, "OpenClaw"),
            AgentType::Cline => write!(f, "Cline"),
            AgentType::Hermes => write!(f, "Hermes Agent"),
            AgentType::CodeBuddy => write!(f, "CodeBuddy"),
            AgentType::KimiCode => write!(f, "Kimi Code"),
            AgentType::Pi => write!(f, "Pi"),
            AgentType::Grok => write!(f, "Grok"),
            AgentType::Cursor => write!(f, "Cursor"),
            AgentType::DeepSeek => write!(f, "DeepSeek Harness"),
            AgentType::Qoder => write!(f, "Qoder"),
            AgentType::Antigravity => write!(f, "Google Antigravity"),
            AgentType::Kiro => write!(f, "Kiro CLI"),
            AgentType::ZCode => write!(f, "ZCode"),
            AgentType::Trae => write!(f, "TRAE CLI"),
            AgentType::CommandCode => write!(f, "Command Code"),
            AgentType::MiniMaxCode => write!(f, "MiniMax Code"),
            AgentType::Copilot => write!(f, "GitHub Copilot"),
            // Prefer the registered display name; fall back to the raw id when
            // the registry has not been hydrated (or the agent was deleted
            // while conversations still reference it), and in a program that
            // has no registry at all (no resolver set).
            AgentType::Custom(id) => {
                let id: &str = id;
                if is_reserved_extension_agent_id(id) {
                    if let Some(name) = EXTENSION_AGENT_DISPLAY_NAME_RESOLVER
                        .get()
                        .and_then(|resolve| resolve(id))
                    {
                        return write!(f, "{name}");
                    }
                }
                match DISPLAY_NAME_RESOLVER.get().and_then(|resolve| resolve(id)) {
                    Some(name) => write!(f, "{name}"),
                    None => write!(f, "{id}"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_wire_names_are_unchanged() {
        // These strings are persisted in `conversation.agent_type` and
        // `agent_setting.agent_type`; changing one silently orphans rows.
        let expected = [
            (AgentType::ClaudeCode, "claude_code"),
            (AgentType::Codex, "codex"),
            (AgentType::OpenCode, "open_code"),
            (AgentType::Gemini, "gemini"),
            (AgentType::OpenClaw, "open_claw"),
            (AgentType::Cline, "cline"),
            (AgentType::Hermes, "hermes"),
            (AgentType::CodeBuddy, "code_buddy"),
            (AgentType::KimiCode, "kimi_code"),
            (AgentType::Pi, "pi"),
            (AgentType::Grok, "grok"),
            (AgentType::Cursor, "cursor"),
            (AgentType::DeepSeek, "deepseek"),
            (AgentType::Qoder, "qoder"),
            (AgentType::Antigravity, "antigravity"),
            (AgentType::Kiro, "kiro"),
            (AgentType::ZCode, "zcode"),
            (AgentType::Trae, "trae"),
            (AgentType::CommandCode, "command_code"),
            (AgentType::MiniMaxCode, "minimax_code"),
            (AgentType::Copilot, "copilot"),
        ];
        for (agent, wire) in expected {
            assert_eq!(agent.as_wire(), wire);
            assert_eq!(AgentType::from_wire(wire), Some(agent));
            // The JSON form is what `serde_json::to_string` writes to the DB.
            assert_eq!(
                serde_json::to_string(&agent).unwrap(),
                format!("\"{wire}\"")
            );
            assert_eq!(
                serde_json::from_str::<AgentType>(&format!("\"{wire}\"")).unwrap(),
                agent
            );
        }
        assert_eq!(BUILTIN_AGENT_TYPES.len(), expected.len());
    }

    #[test]
    fn custom_agents_round_trip_through_serde() {
        let agent = AgentType::custom("goose").expect("valid slug");
        assert!(agent.is_custom());
        assert_eq!(agent.custom_id(), Some("goose"));
        assert_eq!(agent.as_wire(), "custom:goose");
        assert_eq!(serde_json::to_string(&agent).unwrap(), "\"custom:goose\"");
        assert_eq!(
            serde_json::from_str::<AgentType>("\"custom:goose\"").unwrap(),
            agent
        );
        // Interning makes equality cheap AND makes the type usable as a map key.
        let again = AgentType::custom("goose").unwrap();
        assert_eq!(agent, again);
        let mut set = std::collections::HashSet::new();
        set.insert(agent);
        assert!(set.contains(&again));
    }

    #[test]
    fn builtins_are_not_custom() {
        for agent in BUILTIN_AGENT_TYPES {
            assert!(!agent.is_custom());
            assert_eq!(agent.custom_id(), None);
        }
    }

    #[test]
    fn unknown_wire_forms_are_rejected() {
        assert_eq!(AgentType::from_wire("nope"), None);
        assert_eq!(AgentType::from_wire(""), None);
        // An empty or malformed slug must not produce a usable custom agent.
        assert_eq!(AgentType::from_wire("custom:"), None);
        assert_eq!(AgentType::from_wire("custom:../escape"), None);
        assert_eq!(AgentType::from_wire("custom:a/b"), None);
        assert!(serde_json::from_str::<AgentType>("\"nope\"").is_err());
    }

    #[test]
    fn zcode_builtin_and_existing_custom_ids_keep_distinct_wire_identities() {
        assert_eq!(AgentType::from_wire("zcode"), Some(AgentType::ZCode));
        // It keeps its conversations itself; a custom agent's are Codeg's to record.
        assert!(!AgentType::ZCode.uses_acp_transcript());
        for id in ["zcode", "zcode-acp"] {
            let custom = AgentType::custom(id).expect("previously valid custom id");
            assert!(custom.uses_acp_transcript());
            let wire = format!("custom:{id}");
            assert_eq!(custom.as_wire(), wire);
            assert_eq!(AgentType::from_wire(&wire), Some(custom));
            let stored = serde_json::to_string(&custom).unwrap();
            assert_eq!(serde_json::from_str::<AgentType>(&stored).unwrap(), custom);
            assert_ne!(custom, AgentType::ZCode);
        }
    }

    #[test]
    fn trae_builtin_and_hand_registered_custom_ids_keep_distinct_wire_identities() {
        assert_eq!(AgentType::from_wire("trae"), Some(AgentType::Trae));
        assert!(AgentType::Trae.uses_acp_transcript());
        // The ids a user could have registered TRAE CLI under by hand before it
        // was built in. They must still parse, or every conversation stored
        // under them would fail to deserialize.
        for id in ["trae", "traecli", "trae-cli"] {
            let custom = AgentType::custom(id).expect("previously valid custom id");
            let wire = format!("custom:{id}");
            assert_eq!(custom.as_wire(), wire);
            assert_eq!(AgentType::from_wire(&wire), Some(custom));
            let stored = serde_json::to_string(&custom).unwrap();
            assert_eq!(serde_json::from_str::<AgentType>(&stored).unwrap(), custom);
            assert_ne!(custom, AgentType::Trae);
        }
    }

    #[test]
    fn command_code_builtin_and_hand_registered_custom_ids_keep_distinct_wire_identities() {
        assert_eq!(
            AgentType::from_wire("command_code"),
            Some(AgentType::CommandCode)
        );
        assert!(AgentType::CommandCode.uses_acp_transcript());
        assert_eq!(AgentType::CommandCode.to_string(), "Command Code");
        // Command Code is not in the ACP registry, so before it was built in it
        // ran only as a hand-registered custom agent, under an id the user
        // picked — the package name, its bin names, or the built-in's own wire
        // spelling. Every one of them must still parse, or the conversations
        // stored under it would fail to deserialize.
        for id in ["command-code", "commandcode", "command_code", "cmd", "cmdc"] {
            let custom = AgentType::custom(id).expect("previously valid custom id");
            let wire = format!("custom:{id}");
            assert_eq!(custom.as_wire(), wire);
            assert_eq!(AgentType::from_wire(&wire), Some(custom));
            let stored = serde_json::to_string(&custom).unwrap();
            assert_eq!(serde_json::from_str::<AgentType>(&stored).unwrap(), custom);
            assert_ne!(custom, AgentType::CommandCode);
        }
    }

    #[test]
    fn minimax_code_builtin_preserves_hand_registered_custom_identities() {
        assert!(AgentType::MiniMaxCode.uses_acp_transcript());
        assert_eq!(AgentType::MiniMaxCode.to_string(), "MiniMax Code");
        for id in ["mcode", "minimax-code", "minimax_code"] {
            let custom = AgentType::custom(id).expect("previously valid custom id");
            assert_eq!(AgentType::from_wire(&format!("custom:{id}")), Some(custom));
            assert_ne!(custom, AgentType::MiniMaxCode);
        }
    }

    #[test]
    fn copilot_builtin_and_registry_added_custom_ids_keep_distinct_wire_identities() {
        assert_eq!(AgentType::from_wire("copilot"), Some(AgentType::Copilot));
        assert_eq!(AgentType::Copilot.to_string(), "GitHub Copilot");
        // It keeps a transcript of its own, which is what codeg reads.
        assert!(!AgentType::Copilot.uses_acp_transcript());
        // The ACP registry's id and what a user would have typed by hand: the
        // conversations stored under them must still parse.
        for id in ["github-copilot-cli", "github-copilot", "copilot"] {
            let custom = AgentType::custom(id).expect("previously valid custom id");
            let wire = format!("custom:{id}");
            assert_eq!(custom.as_wire(), wire);
            assert_eq!(AgentType::from_wire(&wire), Some(custom));
            let stored = serde_json::to_string(&custom).unwrap();
            assert_eq!(serde_json::from_str::<AgentType>(&stored).unwrap(), custom);
            assert_ne!(custom, AgentType::Copilot);
        }
    }

    #[test]
    fn custom_id_rejects_path_traversal_and_builtin_shadowing() {
        for bad in [
            "",
            ".",
            "..",
            ".hidden",
            "a/b",
            "a\\b",
            "a:b",
            "a b",
            "with\0nul",
            // Shadowing a built-in would make `from_wire` ambiguous.
            "codex",
            "claude_code",
            "deepseek",
            "qoder",
            "antigravity",
            "kiro",
        ] {
            assert!(
                !is_valid_custom_agent_id(bad),
                "{bad:?} must be rejected as a custom agent id"
            );
            assert_eq!(AgentType::custom(bad), None);
        }
        assert!(is_valid_custom_agent_id("goose"));
        assert!(is_valid_custom_agent_id("qwen-code"));
        assert!(is_valid_custom_agent_id("github-copilot-cli"));
        assert!(is_valid_custom_agent_id("my_agent.v2"));
        // 64 chars is the ceiling.
        assert!(is_valid_custom_agent_id(&"a".repeat(64)));
        assert!(!is_valid_custom_agent_id(&"a".repeat(65)));
    }

    #[test]
    fn ordering_places_custom_after_builtins() {
        assert!(AgentType::CommandCode < AgentType::custom("goose").unwrap());
        assert!(AgentType::ClaudeCode < AgentType::Cursor);
        assert!(AgentType::Cursor < AgentType::DeepSeek);
        assert!(AgentType::DeepSeek < AgentType::Qoder);
        assert!(AgentType::Qoder < AgentType::Antigravity);
        assert!(AgentType::Antigravity < AgentType::Kiro);
        assert!(AgentType::Kiro < AgentType::ZCode);
        assert!(AgentType::ZCode < AgentType::Trae);
        assert!(AgentType::Trae < AgentType::CommandCode);
        assert!(AgentType::MiniMaxCode < AgentType::Copilot);
        assert!(AgentType::Copilot < AgentType::custom("aaa").unwrap());
        // Custom agents order lexicographically among themselves.
        assert!(AgentType::custom("aaa").unwrap() < AgentType::custom("bbb").unwrap());
    }

    #[test]
    fn display_falls_back_to_id_when_registry_is_empty() {
        // No registry hydration in this test, so Display must degrade to the
        // raw slug rather than panic or print `Custom("…")`.
        let agent = AgentType::custom("some-unregistered-agent").unwrap();
        assert_eq!(agent.to_string(), "some-unregistered-agent");
    }

    #[test]
    fn ext_agent_id_parses_into_extension_and_agent() {
        let parts = parse_extension_agent_id("ext~acme.linear-board~claude").expect("well formed");
        assert_eq!(parts.extension_id, "acme.linear-board");
        assert_eq!(parts.agent_id, "claude");
        assert!(is_valid_extension_agent_id("ext~acme.linear-board~claude"));
        // The agent part keeps the character set a user's id has.
        let parts = parse_extension_agent_id("ext~a1.b-2~My_Agent.v2").expect("well formed");
        assert_eq!(parts.extension_id, "a1.b-2");
        assert_eq!(parts.agent_id, "My_Agent.v2");
        assert_eq!(
            format_extension_agent_id("acme.linear-board", "claude").as_deref(),
            Some("ext~acme.linear-board~claude")
        );
    }

    #[test]
    fn ext_agent_id_rejects_malformed_parts() {
        for bad in [
            "",
            "ext~",
            "ext~~",
            "ext~acme.board",
            "ext~acme.board~",
            "ext~~agent",
            // The extension id is exactly two segments.
            "ext~acme~agent",
            "ext~acme.board.extra~agent",
            "ext~.board~agent",
            "ext~acme.~agent",
            // Lowercase letters, digits and hyphens only.
            "ext~Acme.board~agent",
            "ext~acme.bo_ard~agent",
            "ext~acme.bo ard~agent",
            // One separator each side: a third `~` has nowhere to go.
            "ext~acme.board~agent~more",
            "ext~acme.board~~agent",
            // The agent part is one safe path component.
            "ext~acme.board~.hidden",
            "ext~acme.board~a/b",
            "ext~acme.board~a\\b",
            "ext~acme.board~a:b",
            "ext~acme.board~a b",
            "ext~acme.board~..",
            // Not the reserved prefix.
            "EXT~acme.board~agent",
            "ext-acme.board~agent",
            "xext~acme.board~agent",
        ] {
            assert!(
                parse_extension_agent_id(bad).is_none(),
                "{bad:?} must be rejected as an extension agent id"
            );
            assert!(!is_valid_extension_agent_id(bad));
        }
        assert_eq!(format_extension_agent_id("acme.board~x", "agent"), None);
        assert_eq!(format_extension_agent_id("acme.board", "a~b"), None);
        assert_eq!(format_extension_agent_id("acme", "agent"), None);
        assert_eq!(format_extension_agent_id("acme.board", ""), None);
    }

    #[test]
    fn ext_agent_id_is_capped_at_64_bytes_overall() {
        // "ext~" (4) + "acme.board" (10) + "~" (1) = 15, which leaves 49.
        let fits = format!("ext~acme.board~{}", "a".repeat(49));
        assert_eq!(fits.len(), MAX_CUSTOM_AGENT_ID_LEN);
        assert!(is_valid_extension_agent_id(&fits));
        assert!(AgentType::custom(&fits).is_some());
        let over = format!("ext~acme.board~{}", "a".repeat(50));
        assert!(!is_valid_extension_agent_id(&over));
        assert_eq!(AgentType::custom(&over), None);
        assert_eq!(
            format_extension_agent_id("acme.board", &"a".repeat(50)),
            None
        );
        assert_eq!(AgentType::extension("acme.board", &"a".repeat(50)), None);
    }

    #[test]
    fn ext_agent_id_is_never_a_user_id() {
        // The two families are disjoint: `~` is what reserves the namespace.
        for id in ["ext~acme.board~claude", "ext~a.b~c", "ext~", "a~b", "~"] {
            assert!(
                !is_valid_custom_agent_id(id),
                "{id:?} must not pass the rule for ids a user registers"
            );
            assert_eq!(AgentType::user_custom(id), None);
        }
        assert!(is_reserved_extension_agent_id("ext~acme.board~claude"));
        // Reserved covers the malformed ones too: a stored row under any of
        // them is an invalid row, not an extension agent.
        assert!(is_reserved_extension_agent_id("ext~"));
        assert!(is_reserved_extension_agent_id("ext~garbage"));
        assert!(!is_reserved_extension_agent_id("extension"));
        assert!(!is_reserved_extension_agent_id("goose"));
        // And a user's id is not an extension agent's.
        for id in ["goose", "qwen-code", "ext", "ext-agent", "my_agent.v2"] {
            assert!(!is_valid_extension_agent_id(id));
            assert!(AgentType::user_custom(id).is_some());
            assert_eq!(AgentType::user_custom(id), AgentType::custom(id));
        }
    }

    #[test]
    fn ext_agent_id_round_trips_as_a_custom_agent_type() {
        let agent = AgentType::extension("acme.board", "claude").expect("well formed");
        assert!(agent.is_custom());
        assert!(agent.is_extension_agent());
        assert!(agent.uses_acp_transcript());
        assert_eq!(agent.custom_id(), Some("ext~acme.board~claude"));
        assert_eq!(agent.as_wire(), "custom:ext~acme.board~claude");
        let parts = agent.extension_agent().expect("an extension agent");
        assert_eq!(parts.extension_id, "acme.board");
        assert_eq!(parts.agent_id, "claude");
        // Both doors take it: the raw id and the wire form.
        assert_eq!(AgentType::custom("ext~acme.board~claude"), Some(agent));
        assert_eq!(
            AgentType::from_wire("custom:ext~acme.board~claude"),
            Some(agent)
        );
        assert_eq!(
            serde_json::to_string(&agent).unwrap(),
            "\"custom:ext~acme.board~claude\""
        );
        assert_eq!(
            serde_json::from_str::<AgentType>("\"custom:ext~acme.board~claude\"").unwrap(),
            agent
        );
        // A malformed id in the reserved namespace is no agent at all.
        assert_eq!(AgentType::from_wire("custom:ext~acme~claude"), None);
        assert_eq!(AgentType::from_wire("custom:ext~"), None);
    }

    #[test]
    fn ext_agent_id_is_absent_from_builtins_and_user_agents() {
        for agent in BUILTIN_AGENT_TYPES {
            assert_eq!(agent.extension_agent(), None);
            assert!(!agent.is_extension_agent());
        }
        let user = AgentType::custom("goose").unwrap();
        assert_eq!(user.extension_agent(), None);
        assert!(!user.is_extension_agent());
    }

    #[test]
    fn ext_agent_id_displays_as_the_raw_id_without_a_resolver() {
        // No extension catalog in this test: like a custom agent whose
        // definition is gone, the id itself is what shows.
        let agent = AgentType::extension("acme.board", "claude").unwrap();
        assert_eq!(agent.to_string(), "ext~acme.board~claude");
    }
}
