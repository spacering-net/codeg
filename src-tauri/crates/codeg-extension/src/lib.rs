//! Codeg's extension contract.
//!
//! Everything the programs and crates around an extension agree on lives here,
//! once: the manifest and how it is validated, what an installed extension is
//! on disk, the host API method table and the JSON-RPC process protocol, the
//! hook payloads, the traits the runtime, the installer and the ACP seams talk
//! through, and the revocation gate that makes "this extension was just
//! disabled" a hard edge instead of a race.
//!
//! This is a bottom-layer crate, on the same level as `codeg-protocol`: it
//! depends on no upper crate, and on neither tauri, axum nor sea-orm. Upper
//! crates implement the traits defined here and inject them at startup; where
//! nothing was injected, the no-op implementations here make the behavior
//! equal to "extensions are not there".
//!
//! # Layout
//!
//! - Core vocabulary, re-exported at the crate root: [`error`], [`ids`],
//!   [`capability`], [`text`].
//! - Package and install side: [`manifest`], [`platform_key`], [`grants`],
//!   [`tree_hash`], [`unpack`], [`atomic`], [`layout`], [`platform`],
//!   [`settings`], [`install`].
//! - Wire types: [`api`] (the method table), [`protocol`], [`events`],
//!   [`contrib`], [`frame`], [`cli_wire`], [`mcp_launch`], [`schema`];
//!   phase two adds [`mounts`] (plan §8.5) and the workspace hooks in
//!   [`hooks::workspace`] (plan §7.6).
//! - Runtime contracts: [`hooks`], [`runtime`], [`gate`], [`tools`],
//!   [`agents`].
//! - `testing` (behind `test-utils`): a programmable, call-recording double
//!   for every trait above.
//!
//! Wire types are defined here once and used as-is by every consumer; nothing
//! else mirrors them.

pub mod agents;
pub mod api;
pub mod atomic;
pub mod capability;
pub mod cli_wire;
pub mod contrib;
pub mod error;
pub mod events;
pub mod frame;
pub mod gate;
pub mod grants;
pub mod hooks;
pub mod ids;
pub mod install;
pub mod layout;
pub mod manifest;
pub mod mcp_launch;
pub mod mounts;
pub mod platform;
pub mod platform_key;
pub mod protocol;
pub mod runtime;
pub mod schema;
pub mod settings;
pub mod text;
pub mod tools;
pub mod tree_hash;
pub mod unpack;

#[cfg(any(test, feature = "test-utils"))]
pub mod testing;

pub use capability::{Capability, EventName, ExecutionSurface, HookEvent, UnknownName};
pub use error::{ExtError, ExtErrorCode, ExtResult};
pub use ids::{
    ActivationId, ActivationRef, ConsentSha256, ContentSha256, ExtensionId, IdError, InstanceId,
    LinkGeneration, PanelKey, RecordGeneration,
};
pub use text::{LocalizedText, TextError};
