//! Frozen agent contracts shared by every layer (DESIGN v3.3 §2–§5C, §16.1):
//! events and items, requests, options, failures, readiness, instances and moves.
//!
//! Owned by task P3; after the freeze only the coordinator changes it (CRs).
//!
//! # Serde convention (the whole contract follows it)
//!
//! - Field names are `snake_case`. Tagged unions are **internally tagged** with
//!   a `"type"` field whose values are `snake_case` variant names
//!   ([`AgentEvent`] uses dotted names such as `"item.upsert"`). Plain string
//!   enums are `snake_case` strings.
//! - Absent beats `null`: an `Option` field is omitted when `None`, a `Vec` or
//!   map when empty, a `bool` flag when `false`; all of them read back as the
//!   default when missing. Numbers and required fields are always written.
//!   Two exceptions: [`SessionCapabilities`] always writes every flag (a
//!   missing one reads as the least capable value), and the clearable fields
//!   of [`SessionPatch`] use `null` to mean "clear" (absent = unchanged).
//! - Timestamps are RFC 3339 UTC strings (`"2026-12-21T10:00:00Z"`).
//! - Identifiers ([`ItemId`], [`TurnId`], [`RequestId`],
//!   [`CredentialBinding`]) are opaque strings; [`AgentInstanceId`] is the
//!   string `"<kind>"` or `"<kind>@<slug>"`.
//! - **Open enums.** Enums that stored or client data must keep reading when a
//!   later version adds a variant are `#[non_exhaustive]` and read an unknown
//!   tag into an explicit last variant: `Unknown` (written `"unknown"`), or
//!   `Other` where the contract already has a catch-all (`FailureClass`,
//!   `StopReason`, …). Reading an unknown variant and writing it back loses
//!   the unknown payload; that is intended. The TS mirror
//!   (`src/lib/agent-contract`) has the same `unknown` / `other` branches.
//! - Nothing that carries a secret is serializable: [`ResolvedLaunch`] (env
//!   values) has neither `Serialize` nor `Deserialize`.

pub mod capabilities;
pub mod dispatch;
pub mod event;
pub mod failure;
pub mod ids;
pub mod instance;
pub mod item;
pub mod launch;
pub mod moves;
pub mod option;
pub mod readiness;
pub mod request;
pub mod session;
pub mod snapshot;
pub mod source;
pub mod trust;

pub use capabilities::*;
pub use dispatch::*;
pub use event::*;
pub use failure::*;
pub use ids::*;
pub use instance::*;
pub use item::*;
pub use launch::*;
pub use moves::*;
pub use option::*;
pub use readiness::*;
pub use request::*;
pub use session::*;
pub use snapshot::*;
pub use source::*;
pub use trust::*;
