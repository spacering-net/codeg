//! The identifiers every part of the extension system shares.
//!
//! All of them are validated newtypes: a value of one of these types is
//! well-formed, so code below the parsing edge never re-checks. The string
//! ones travel as plain JSON strings; [`ActivationRef`] travels as an object.
//!
//! Which id means what:
//!
//! - [`ExtensionId`]: the manifest `id`, `<publisher>.<name>`. Names the
//!   *package*.
//! - [`InstanceId`]: *which copy* is meant: the installed one or the locally
//!   linked development folder (`dev:<id>`, plan §3.2). The runtime, storage,
//!   secrets, panel ids, MCP launch descriptions and tool names all key on
//!   this, never on the bare `ExtensionId`.
//! - [`ActivationId`]: one enablement of one instance. Every enable, reload
//!   and update mints a new one; it is how late work from a stopped activation
//!   is told apart from the current one.
//! - [`ActivationRef`]: `(instance, activation)`, an entry of a hook result's
//!   dependency set and what [`crate::gate::RevocationGate`] checks.

use std::borrow::{Borrow, Cow};
use std::fmt;
use std::str::FromStr;

use schemars::{json_schema, JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::ExtError;

/// Longest [`ExtensionId`], in bytes (the id is ASCII).
pub const MAX_EXTENSION_ID_LEN: usize = 64;

/// Longest [`ActivationId`], in bytes (the id is ASCII).
pub const MAX_ACTIVATION_ID_LEN: usize = 64;

/// What a development instance's id starts with: `dev:acme.board`.
pub const DEV_INSTANCE_PREFIX: &str = "dev:";

/// What a [`PanelKey`] starts with: `ext:acme.board:board`.
pub const PANEL_KEY_PREFIX: &str = "ext:";

/// JSON Schema `pattern` of an [`ExtensionId`] (the length limit and the
/// reserved publisher names are checked on top of it).
pub const EXTENSION_ID_PATTERN: &str =
    r"^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$";

/// JSON Schema `pattern` of an [`InstanceId`].
pub const INSTANCE_ID_PATTERN: &str =
    r"^(?:dev:)?[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$";

/// JSON Schema `pattern` of an [`ActivationId`].
pub const ACTIVATION_ID_PATTERN: &str = r"^[A-Za-z0-9_-]{1,64}$";

/// JSON Schema `pattern` of [`ContentSha256`] and [`ConsentSha256`].
pub const SHA256_HEX_PATTERN: &str = r"^[0-9a-f]{64}$";

/// JSON Schema `pattern` of a [`PanelKey`].
pub const PANEL_KEY_PATTERN: &str =
    r"^ext:(?:dev:)?[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?:.+$";

/// Publisher segments that would make `<publisher>.<name>` a reserved device
/// name as a directory on Windows (`aux.board` is the `AUX` device there).
/// Rejected on every platform so an id valid on one backend is valid on all.
const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com0", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
    "com8", "com9", "lpt0", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// How much of a rejected input an [`IdError`] keeps.
const ID_ERROR_VALUE_MAX_CHARS: usize = 128;

/// A string that is not a well-formed id of the kind asked for.
///
/// Converts into [`ExtError`] as `invalid_params`, so a gateway method can use
/// `?` on a parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {what} {value:?}: {reason}")]
pub struct IdError {
    /// The kind of id that was being read, e.g. `"extension id"`.
    pub what: &'static str,
    /// The rejected input, cut to 128 characters.
    pub value: String,
    /// Why it was rejected.
    pub reason: &'static str,
}

impl IdError {
    fn new(what: &'static str, value: &str, reason: &'static str) -> Self {
        Self {
            what,
            value: value.chars().take(ID_ERROR_VALUE_MAX_CHARS).collect(),
            reason,
        }
    }
}

impl From<IdError> for ExtError {
    fn from(error: IdError) -> Self {
        ExtError::invalid_params(error.to_string())
    }
}

/// The string wire form for a type that has `Display` and
/// `FromStr<Err = IdError>`: serde as a JSON string (validated on read),
/// `TryFrom<String>` / `TryFrom<&str>`, `Into<String>`, and a JSON Schema
/// built by `$schema_fn`.
macro_rules! impl_string_wire {
    ($ty:ident, $schema_fn:path) => {
        impl TryFrom<String> for $ty {
            type Error = IdError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                value.parse()
            }
        }

        impl TryFrom<&str> for $ty {
            type Error = IdError;

            fn try_from(value: &str) -> Result<Self, Self::Error> {
                value.parse()
            }
        }

        impl From<$ty> for String {
            fn from(value: $ty) -> Self {
                value.to_string()
            }
        }

        impl Serialize for $ty {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(self)
            }
        }

        impl<'de> Deserialize<'de> for $ty {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let raw = String::deserialize(deserializer)?;
                raw.parse::<$ty>().map_err(serde::de::Error::custom)
            }
        }

        impl JsonSchema for $ty {
            fn schema_name() -> Cow<'static, str> {
                Cow::Borrowed(stringify!($ty))
            }

            fn schema_id() -> Cow<'static, str> {
                Cow::Borrowed(concat!(module_path!(), "::", stringify!($ty)))
            }

            fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
                $schema_fn()
            }
        }
    };
}

/// `Display`, `AsRef<str>` and `Borrow<str>` for a `String` newtype.
macro_rules! impl_string_newtype {
    ($ty:ident) => {
        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $ty {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl Borrow<str> for $ty {
            fn borrow(&self) -> &str {
                &self.0
            }
        }
    };
}

// ---------------------------------------------------------------------------
// ExtensionId
// ---------------------------------------------------------------------------

/// A manifest `id`: `<publisher>.<name>`.
///
/// Exactly two segments joined by one dot. Each segment is lowercase ASCII
/// letters, digits and hyphens, and neither starts nor ends with a hyphen. The
/// whole id is at most [`MAX_EXTENSION_ID_LEN`] bytes, and the publisher is
/// not a Windows device name (`con`, `aux`, `com1`, …), because the id is used
/// as a directory name on every backend.
///
/// This names the package. Anything that must tell the installed copy from a
/// linked development folder takes an [`InstanceId`] instead.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ExtensionId(String);

impl ExtensionId {
    /// Validates `value` as an extension id.
    pub fn new(value: impl AsRef<str>) -> Result<Self, IdError> {
        value.as_ref().parse()
    }

    /// The id as written in the manifest.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The segment before the dot.
    pub fn publisher(&self) -> &str {
        match self.0.split_once('.') {
            Some((publisher, _)) => publisher,
            // Unreachable: a validated id has exactly one dot.
            None => &self.0,
        }
    }

    /// The segment after the dot.
    pub fn name(&self) -> &str {
        match self.0.split_once('.') {
            Some((_, name)) => name,
            // Unreachable: a validated id has exactly one dot.
            None => &self.0,
        }
    }
}

fn check_id_segment(segment: &str) -> Result<(), &'static str> {
    if segment.is_empty() {
        return Err("publisher and name must not be empty");
    }
    if !segment
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err("only lowercase letters, digits and hyphens are allowed");
    }
    if segment.starts_with('-') || segment.ends_with('-') {
        return Err("publisher and name must not start or end with a hyphen");
    }
    Ok(())
}

fn check_extension_id(value: &str) -> Result<(), &'static str> {
    if value.is_empty() {
        return Err("must not be empty");
    }
    if value.len() > MAX_EXTENSION_ID_LEN {
        return Err("must be at most 64 characters");
    }
    let mut segments = value.split('.');
    let (Some(publisher), Some(name), None) = (segments.next(), segments.next(), segments.next())
    else {
        return Err("must be `<publisher>.<name>` with exactly one dot");
    };
    check_id_segment(publisher)?;
    check_id_segment(name)?;
    if WINDOWS_RESERVED_NAMES.contains(&publisher) {
        return Err("the publisher is a reserved device name on Windows");
    }
    Ok(())
}

impl FromStr for ExtensionId {
    type Err = IdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match check_extension_id(s) {
            Ok(()) => Ok(Self(s.to_owned())),
            Err(reason) => Err(IdError::new("extension id", s, reason)),
        }
    }
}

fn extension_id_schema() -> Schema {
    json_schema!({
        "type": "string",
        "maxLength": MAX_EXTENSION_ID_LEN,
        "pattern": EXTENSION_ID_PATTERN,
        "description": "Extension id `<publisher>.<name>`: two segments of lowercase letters, digits and hyphens."
    })
}

impl_string_newtype!(ExtensionId);
impl_string_wire!(ExtensionId, extension_id_schema);

// ---------------------------------------------------------------------------
// InstanceId
// ---------------------------------------------------------------------------

/// Which copy of an extension: the installed one, or the locally linked
/// development folder.
///
/// The two never share data, secrets, panels, tool names or activations (plan
/// §3.2). Written as the bare id for the installed copy (`acme.board`) and
/// with a `dev:` prefix for the development link (`dev:acme.board`); that
/// string is also the JSON form.
///
/// The `dev:` form is not a valid directory name on Windows. Directory layout
/// comes from [`crate::layout`], never from formatting this id.
///
/// Orders installed instances before development ones, then by id.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum InstanceId {
    /// The installed copy.
    Installed(ExtensionId),
    /// The linked development folder (`codeg-cli extension dev`, plan §9.3).
    Dev(ExtensionId),
}

impl InstanceId {
    /// The installed copy of `id`.
    pub fn installed(id: ExtensionId) -> Self {
        InstanceId::Installed(id)
    }

    /// The development link of `id`.
    pub fn dev(id: ExtensionId) -> Self {
        InstanceId::Dev(id)
    }

    /// The manifest id, whichever copy this is.
    pub fn extension_id(&self) -> &ExtensionId {
        match self {
            InstanceId::Installed(id) | InstanceId::Dev(id) => id,
        }
    }

    /// The manifest id, consuming the instance id.
    pub fn into_extension_id(self) -> ExtensionId {
        match self {
            InstanceId::Installed(id) | InstanceId::Dev(id) => id,
        }
    }

    /// Whether this is the development link.
    pub fn is_dev(&self) -> bool {
        matches!(self, InstanceId::Dev(_))
    }
}

impl From<ExtensionId> for InstanceId {
    /// The installed copy.
    fn from(id: ExtensionId) -> Self {
        InstanceId::Installed(id)
    }
}

impl fmt::Display for InstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InstanceId::Installed(id) => f.write_str(id.as_str()),
            InstanceId::Dev(id) => write!(f, "{DEV_INSTANCE_PREFIX}{id}"),
        }
    }
}

impl FromStr for InstanceId {
    type Err = IdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (dev, bare) = match s.strip_prefix(DEV_INSTANCE_PREFIX) {
            Some(rest) => (true, rest),
            None => (false, s),
        };
        match check_extension_id(bare) {
            Ok(()) => {
                let id = ExtensionId(bare.to_owned());
                Ok(if dev {
                    InstanceId::Dev(id)
                } else {
                    InstanceId::Installed(id)
                })
            }
            Err(reason) => Err(IdError::new("extension instance id", s, reason)),
        }
    }
}

fn instance_id_schema() -> Schema {
    json_schema!({
        "type": "string",
        "pattern": INSTANCE_ID_PATTERN,
        "description": "Which copy of an extension: `<publisher>.<name>` for the installed one, `dev:<publisher>.<name>` for a linked development folder."
    })
}

impl_string_wire!(InstanceId, instance_id_schema);

// ---------------------------------------------------------------------------
// ActivationId, ActivationRef
// ---------------------------------------------------------------------------

/// One enablement of one extension instance.
///
/// Minted by the lifecycle coordinator each time an instance is enabled,
/// reloaded or updated, and never reused. Opaque: compare it, store it, send
/// it; do not read meaning into it. The host mints UUID v4 strings; any 1 to
/// 64 characters of `A-Z a-z 0-9 _ -` parse, so tests can use short readable
/// ones.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ActivationId(String);

impl ActivationId {
    /// A fresh, random id (UUID v4).
    pub fn generate() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }

    /// Validates `value` as an activation id.
    pub fn new(value: impl AsRef<str>) -> Result<Self, IdError> {
        value.as_ref().parse()
    }

    /// The id as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for ActivationId {
    type Err = IdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.is_empty() {
            return Err(IdError::new("activation id", s, "must not be empty"));
        }
        if s.len() > MAX_ACTIVATION_ID_LEN {
            return Err(IdError::new(
                "activation id",
                s,
                "must be at most 64 characters",
            ));
        }
        if !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(IdError::new(
                "activation id",
                s,
                "only letters, digits, hyphens and underscores are allowed",
            ));
        }
        Ok(Self(s.to_owned()))
    }
}

fn activation_id_schema() -> Schema {
    json_schema!({
        "type": "string",
        "pattern": ACTIVATION_ID_PATTERN,
        "description": "Opaque id of one enablement of an extension; a new one is minted on every enable, reload and update."
    })
}

impl_string_newtype!(ActivationId);
impl_string_wire!(ActivationId, activation_id_schema);

// An entry of a hook result's dependency set, and the thing
// `crate::gate::RevocationGate` checks and revokes. A result that was shaped
// by an extension is only valid while that extension's activation is; carrying
// the pair lets the place that finally uses the result re-check it under the
// gate. (The doc comment below is the published schema's description.)

/// One activation of one extension instance: which copy of which extension,
/// and which enablement of it.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub struct ActivationRef {
    /// Which copy of which extension.
    pub instance: InstanceId,
    /// Which enablement of it.
    pub activation: ActivationId,
}

impl ActivationRef {
    /// The pair.
    pub fn new(instance: InstanceId, activation: ActivationId) -> Self {
        Self {
            instance,
            activation,
        }
    }
}

impl fmt::Display for ActivationRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.instance, self.activation)
    }
}

// ---------------------------------------------------------------------------
// ContentSha256, ConsentSha256
// ---------------------------------------------------------------------------

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn hex_lower(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

fn sha256_hex_schema(description: &str) -> Schema {
    json_schema!({
        "type": "string",
        "pattern": SHA256_HEX_PATTERN,
        "description": description
    })
}

/// A SHA-256 digest newtype written as 64 lowercase hex digits.
macro_rules! sha256_hex_id {
    ($(#[$meta:meta])* $ty:ident, $what:literal, $schema_fn:ident, $description:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $ty(String);

        impl $ty {
            /// Validates `value`: exactly 64 lowercase hex digits.
            pub fn new(value: impl AsRef<str>) -> Result<Self, IdError> {
                value.as_ref().parse()
            }

            /// The digest's hex form.
            pub fn from_bytes(digest: [u8; 32]) -> Self {
                Self(hex_lower(&digest))
            }

            /// The 64 hex digits.
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// The first 12 hex digits, for logs and UI.
            pub fn short(&self) -> &str {
                // A validated value is 64 ASCII bytes.
                &self.0[..12]
            }
        }

        impl FromStr for $ty {
            type Err = IdError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                if is_sha256_hex(s) {
                    Ok(Self(s.to_owned()))
                } else {
                    Err(IdError::new(
                        $what,
                        s,
                        "must be exactly 64 lowercase hex digits",
                    ))
                }
            }
        }

        fn $schema_fn() -> Schema {
            sha256_hex_schema($description)
        }

        impl_string_newtype!($ty);
        impl_string_wire!($ty, $schema_fn);
    };
}

sha256_hex_id!(
    /// A package's tree hash (`contentSha256`, plan §3.3): identifies the
    /// bytes of one revision. It is the revision's directory name under
    /// `installs/<ext_id>/`, what preview and confirm compare, and part of a
    /// code extension's consent fingerprint. Computed by [`crate::tree_hash`].
    ContentSha256,
    "content sha256",
    content_sha256_schema,
    "Tree hash of an extension package: 64 lowercase hex digits."
);

sha256_hex_id!(
    /// A consent fingerprint (`consentSha256`, plan §3.3): what the user
    /// agreed to. For a code extension it covers the grant set and the tree
    /// hash; for a declarative one, the grant set alone. A different value on
    /// update means the user must consent again. Computed by [`crate::grants`].
    ConsentSha256,
    "consent sha256",
    consent_sha256_schema,
    "Consent fingerprint of an extension revision: 64 lowercase hex digits."
);

// ---------------------------------------------------------------------------
// RecordGeneration, LinkGeneration
// ---------------------------------------------------------------------------

/// A monotonically increasing `u64` counter newtype, a bare number on the
/// wire.
macro_rules! generation_counter {
    ($(#[$meta:meta])* $ty:ident) => {
        $(#[$meta])*
        #[derive(
            Debug,
            Clone,
            Copy,
            PartialEq,
            Eq,
            Hash,
            PartialOrd,
            Ord,
            Default,
            Serialize,
            Deserialize,
            JsonSchema,
        )]
        #[serde(transparent)]
        pub struct $ty(pub u64);

        impl $ty {
            /// The generation with the given number.
            pub const fn new(value: u64) -> Self {
                Self(value)
            }

            /// The number.
            pub const fn get(self) -> u64 {
                self.0
            }

            /// The generation after this one.
            #[must_use]
            pub const fn next(self) -> Self {
                Self(self.0.saturating_add(1))
            }
        }

        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0)
            }
        }

        impl From<u64> for $ty {
            fn from(value: u64) -> Self {
                Self(value)
            }
        }

        impl From<$ty> for u64 {
            fn from(value: $ty) -> Self {
                value.0
            }
        }
    };
}

generation_counter!(
    /// The generation of an extension's install record. Every committed change
    /// to the record bumps it. A preview remembers the generation it was made
    /// against, and confirm fails if the record has moved since: the user must
    /// be confirming the state they were shown.
    RecordGeneration
);

generation_counter!(
    /// The generation of a local development link. Bumped each time the link
    /// is created or re-created, so a reload request that belongs to an older
    /// link is dropped.
    LinkGeneration
);

// ---------------------------------------------------------------------------
// PanelKey
// ---------------------------------------------------------------------------

/// The frontend's id of an extension panel: `ext:<instance>:<panel>`, e.g.
/// `ext:acme.board:board` or `ext:dev:acme.board:board`.
///
/// `panel` is the panel's `id` from the manifest. The string form is the JSON
/// form. Parsing takes everything after the instance's colon as the panel id
/// and only requires it to be non-empty; the manifest validator owns the
/// panel id's character set.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PanelKey {
    /// Which copy of which extension contributes the panel.
    pub instance: InstanceId,
    /// The panel's `id` in that extension's manifest.
    pub panel: String,
}

impl PanelKey {
    /// The key of `panel` contributed by `instance`.
    pub fn new(instance: InstanceId, panel: impl Into<String>) -> Self {
        Self {
            instance,
            panel: panel.into(),
        }
    }
}

impl fmt::Display for PanelKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{PANEL_KEY_PREFIX}{}:{}", self.instance, self.panel)
    }
}

impl FromStr for PanelKey {
    type Err = IdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let Some(rest) = s.strip_prefix(PANEL_KEY_PREFIX) else {
            return Err(IdError::new("panel key", s, "must start with `ext:`"));
        };
        let (dev, rest) = match rest.strip_prefix(DEV_INSTANCE_PREFIX) {
            Some(after) => (true, after),
            None => (false, rest),
        };
        let Some((bare, panel)) = rest.split_once(':') else {
            return Err(IdError::new(
                "panel key",
                s,
                "must be `ext:<instance>:<panel>`",
            ));
        };
        if let Err(reason) = check_extension_id(bare) {
            return Err(IdError::new("panel key", s, reason));
        }
        if panel.is_empty() {
            return Err(IdError::new(
                "panel key",
                s,
                "the panel id must not be empty",
            ));
        }
        let id = ExtensionId(bare.to_owned());
        Ok(Self {
            instance: if dev {
                InstanceId::Dev(id)
            } else {
                InstanceId::Installed(id)
            },
            panel: panel.to_owned(),
        })
    }
}

fn panel_key_schema() -> Schema {
    json_schema!({
        "type": "string",
        "pattern": PANEL_KEY_PATTERN,
        "description": "Frontend id of an extension panel: `ext:<instance>:<panel>`."
    })
}

impl_string_wire!(PanelKey, panel_key_schema);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::{BTreeMap, HashMap};

    fn ext(id: &str) -> ExtensionId {
        id.parse().expect("valid extension id")
    }

    #[test]
    fn ids_extension_id_accepts_two_lowercase_segments() {
        for ok in [
            "acme.board",
            "acme.linear-board",
            "a.b",
            "0x.9",
            "my-org.my-ext-2",
        ] {
            let id = ExtensionId::new(ok).expect(ok);
            assert_eq!(id.as_str(), ok);
            assert_eq!(id.to_string(), ok);
        }
        let id = ext("acme.linear-board");
        assert_eq!(id.publisher(), "acme");
        assert_eq!(id.name(), "linear-board");
    }

    #[test]
    fn ids_extension_id_rejects_malformed_values() {
        for bad in [
            "",
            "acme",
            "acme.",
            ".board",
            "acme.board.extra",
            "Acme.board",
            "acme.Board",
            "acme_x.board",
            "acme.bo ard",
            "-acme.board",
            "acme-.board",
            "acme.-board",
            "acme.board-",
            "acme/board.x",
            "dev:acme.board",
            "acmé.board",
            "aux.board",
            "con.x",
            "com1.x",
            "lpt9.x",
        ] {
            let error = ExtensionId::new(bad).expect_err(bad);
            assert_eq!(error.what, "extension id");
        }
    }

    #[test]
    fn ids_extension_id_allows_reserved_words_outside_the_publisher() {
        // Only the part before the first dot decides the Windows device name.
        assert!(ExtensionId::new("acme.con").is_ok());
        assert!(ExtensionId::new("console.x").is_ok());
        assert!(ExtensionId::new("com10.x").is_ok());
    }

    #[test]
    fn ids_extension_id_enforces_the_length_limit() {
        let publisher = "p".repeat(31);
        let name = "n".repeat(32);
        let at_limit = format!("{publisher}.{name}");
        assert_eq!(at_limit.len(), MAX_EXTENSION_ID_LEN);
        assert!(ExtensionId::new(&at_limit).is_ok());
        let over = format!("{at_limit}n");
        assert!(ExtensionId::new(over).is_err());
    }

    #[test]
    fn ids_extension_id_serde_is_a_validated_string() {
        let id = ext("acme.board");
        assert_eq!(
            serde_json::to_value(&id).expect("serialize"),
            json!("acme.board")
        );
        let back: ExtensionId = serde_json::from_value(json!("acme.board")).expect("deserialize");
        assert_eq!(back, id);
        assert!(serde_json::from_value::<ExtensionId>(json!("Acme.Board")).is_err());
        assert!(serde_json::from_value::<ExtensionId>(json!(42)).is_err());
    }

    #[test]
    fn ids_extension_id_works_as_a_map_key_and_borrows_as_str() {
        let mut by_id: HashMap<ExtensionId, u32> = HashMap::new();
        by_id.insert(ext("acme.board"), 1);
        assert_eq!(by_id.get("acme.board"), Some(&1));

        let mut sorted: BTreeMap<ExtensionId, u32> = BTreeMap::new();
        sorted.insert(ext("b.b"), 2);
        sorted.insert(ext("a.a"), 1);
        let wire = serde_json::to_string(&sorted).expect("serialize map");
        assert_eq!(wire, r#"{"a.a":1,"b.b":2}"#);
        let back: BTreeMap<ExtensionId, u32> =
            serde_json::from_str(&wire).expect("deserialize map");
        assert_eq!(back, sorted);
    }

    #[test]
    fn ids_extension_id_conversions() {
        let from_string =
            ExtensionId::try_from(String::from("acme.board")).expect("try_from String");
        let from_str = ExtensionId::try_from("acme.board").expect("try_from &str");
        assert_eq!(from_string, from_str);
        let text: String = from_string.into();
        assert_eq!(text, "acme.board");
        let as_ref: &str = from_str.as_ref();
        assert_eq!(as_ref, "acme.board");
    }

    #[test]
    fn ids_instance_id_displays_and_parses_both_namespaces() {
        let installed = InstanceId::installed(ext("acme.board"));
        let dev = InstanceId::dev(ext("acme.board"));
        assert_eq!(installed.to_string(), "acme.board");
        assert_eq!(dev.to_string(), "dev:acme.board");
        assert_eq!(
            "acme.board".parse::<InstanceId>().expect("parse"),
            installed
        );
        assert_eq!("dev:acme.board".parse::<InstanceId>().expect("parse"), dev);
        assert!(!installed.is_dev());
        assert!(dev.is_dev());
        assert_eq!(installed.extension_id(), dev.extension_id());
        assert_ne!(installed, dev);
        assert_eq!(InstanceId::from(ext("acme.board")), installed);
        assert_eq!(dev.into_extension_id(), ext("acme.board"));
    }

    #[test]
    fn ids_instance_id_rejects_malformed_values() {
        for bad in [
            "",
            "dev:",
            "dev:acme",
            "dev:dev:acme.board",
            "DEV:acme.board",
            "dev: acme.board",
        ] {
            let error = bad.parse::<InstanceId>().expect_err(bad);
            assert_eq!(error.what, "extension instance id");
        }
    }

    #[test]
    fn ids_instance_id_serde_is_the_display_string() {
        let dev = InstanceId::dev(ext("acme.board"));
        assert_eq!(
            serde_json::to_value(&dev).expect("serialize"),
            json!("dev:acme.board")
        );
        let back: InstanceId =
            serde_json::from_value(json!("dev:acme.board")).expect("deserialize");
        assert_eq!(back, dev);
        assert!(serde_json::from_value::<InstanceId>(json!("dev:Bad")).is_err());
    }

    #[test]
    fn ids_instance_id_orders_installed_before_dev() {
        let mut ids = vec![
            InstanceId::dev(ext("a.a")),
            InstanceId::installed(ext("b.b")),
            InstanceId::installed(ext("a.a")),
        ];
        ids.sort();
        assert_eq!(
            ids,
            vec![
                InstanceId::installed(ext("a.a")),
                InstanceId::installed(ext("b.b")),
                InstanceId::dev(ext("a.a")),
            ]
        );
    }

    #[test]
    fn ids_activation_id_generate_is_unique_and_parses_back() {
        let first = ActivationId::generate();
        let second = ActivationId::generate();
        assert_ne!(first, second);
        assert_eq!(first.as_str().len(), 36);
        let back: ActivationId = first.as_str().parse().expect("parse generated id");
        assert_eq!(back, first);
    }

    #[test]
    fn ids_activation_id_validates_its_character_set() {
        assert!(ActivationId::new("a1").is_ok());
        assert!(ActivationId::new("A_b-9").is_ok());
        assert!(ActivationId::new("x".repeat(MAX_ACTIVATION_ID_LEN)).is_ok());
        for bad in ["", "a b", "a:b", "a/b", "é"] {
            let error = ActivationId::new(bad).expect_err(bad);
            assert_eq!(error.what, "activation id");
        }
        assert!(ActivationId::new("x".repeat(MAX_ACTIVATION_ID_LEN + 1)).is_err());
        assert!(serde_json::from_value::<ActivationId>(json!("")).is_err());
    }

    #[test]
    fn ids_activation_ref_serde_and_display() {
        let reference = ActivationRef::new(
            InstanceId::dev(ext("acme.board")),
            ActivationId::new("act-1").expect("valid"),
        );
        assert_eq!(reference.to_string(), "dev:acme.board@act-1");
        let wire = serde_json::to_value(&reference).expect("serialize");
        assert_eq!(
            wire,
            json!({ "instance": "dev:acme.board", "activation": "act-1" })
        );
        let back: ActivationRef = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, reference);
    }

    #[test]
    fn ids_sha256_newtypes_validate_and_hex_encode() {
        let hex = "0123456789abcdef".repeat(4);
        let content = ContentSha256::new(&hex).expect("valid");
        assert_eq!(content.as_str(), hex);
        assert_eq!(content.short(), "0123456789ab");
        assert_eq!(content.to_string(), hex);

        for bad in [
            String::new(),
            "0123".to_owned(),
            hex.to_uppercase(),
            format!("{hex}0"),
            "g".repeat(64),
        ] {
            assert!(ContentSha256::new(&bad).is_err(), "{bad}");
            assert!(ConsentSha256::new(&bad).is_err(), "{bad}");
        }

        let mut digest = [0u8; 32];
        digest[0] = 0xab;
        digest[31] = 0x0f;
        let from_bytes = ContentSha256::from_bytes(digest);
        assert!(from_bytes.as_str().starts_with("ab00"));
        assert!(from_bytes.as_str().ends_with("0f"));
        assert_eq!(from_bytes.as_str().len(), 64);
        assert_eq!(
            ConsentSha256::from_bytes(digest).as_str(),
            from_bytes.as_str()
        );

        let wire = serde_json::to_value(&content).expect("serialize");
        assert_eq!(wire, json!(hex));
        let back: ContentSha256 = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, content);
        assert!(serde_json::from_value::<ConsentSha256>(json!("nope")).is_err());
    }

    #[test]
    fn ids_generations_are_plain_numbers_and_ordered() {
        let first = RecordGeneration::new(1);
        assert_eq!(first.get(), 1);
        assert_eq!(first.next(), RecordGeneration(2));
        assert!(first < first.next());
        assert_eq!(RecordGeneration::default().get(), 0);
        assert_eq!(
            RecordGeneration(u64::MAX).next(),
            RecordGeneration(u64::MAX)
        );
        assert_eq!(serde_json::to_value(first).expect("serialize"), json!(1));
        let back: RecordGeneration = serde_json::from_value(json!(7)).expect("deserialize");
        assert_eq!(back, RecordGeneration(7));
        assert_eq!(first.to_string(), "1");

        let link = LinkGeneration::from(3);
        assert_eq!(u64::from(link), 3);
        assert_eq!(link.next().get(), 4);
        assert_eq!(serde_json::to_value(link).expect("serialize"), json!(3));
    }

    #[test]
    fn ids_panel_key_round_trips_for_both_namespaces() {
        let installed = PanelKey::new(InstanceId::installed(ext("acme.board")), "board");
        assert_eq!(installed.to_string(), "ext:acme.board:board");
        assert_eq!(
            "ext:acme.board:board".parse::<PanelKey>().expect("parse"),
            installed
        );

        let dev = PanelKey::new(InstanceId::dev(ext("acme.board")), "board");
        assert_eq!(dev.to_string(), "ext:dev:acme.board:board");
        assert_eq!(
            "ext:dev:acme.board:board"
                .parse::<PanelKey>()
                .expect("parse"),
            dev
        );
        assert_ne!(installed, dev);

        let wire = serde_json::to_value(&dev).expect("serialize");
        assert_eq!(wire, json!("ext:dev:acme.board:board"));
        let back: PanelKey = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, dev);
    }

    #[test]
    fn ids_panel_key_rejects_malformed_values() {
        for bad in [
            "",
            "acme.board:board",
            "ext:acme.board",
            "ext:acme.board:",
            "ext::board",
            "ext:dev:board",
            "ext:Acme.board:board",
            "panel:acme.board:board",
        ] {
            let error = bad.parse::<PanelKey>().expect_err(bad);
            assert_eq!(error.what, "panel key");
        }
    }

    #[test]
    fn ids_id_error_converts_to_invalid_params_and_truncates_the_value() {
        let long = "X".repeat(500);
        let error = ExtensionId::new(long).expect_err("too long");
        assert_eq!(error.value.chars().count(), 128);
        let ext_error: ExtError = error.into();
        assert!(ext_error.is(crate::error::ExtErrorCode::InvalidParams));
        assert!(ext_error.message.contains("extension id"));
    }

    #[test]
    fn ids_schemas_are_named_string_definitions() {
        let schema = schemars::schema_for!(ActivationRef);
        let value = schema.as_value();
        assert_eq!(
            value.pointer("/properties/instance/$ref"),
            Some(&json!("#/$defs/InstanceId"))
        );
        assert_eq!(
            value.pointer("/$defs/InstanceId/type"),
            Some(&json!("string"))
        );
        assert_eq!(
            value.pointer("/$defs/ActivationId/pattern"),
            Some(&json!(ACTIVATION_ID_PATTERN))
        );

        let id_schema = schemars::schema_for!(ExtensionId);
        assert_eq!(
            id_schema.as_value().pointer("/type"),
            Some(&json!("string"))
        );
        assert_eq!(
            id_schema.as_value().pointer("/maxLength"),
            Some(&json!(MAX_EXTENSION_ID_LEN))
        );

        let generation = schemars::schema_for!(RecordGeneration);
        assert_eq!(
            generation.as_value().pointer("/type"),
            Some(&json!("integer"))
        );
    }
}
