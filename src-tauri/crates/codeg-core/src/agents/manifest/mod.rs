//! Signed compatibility manifest (DESIGN §8.8, §4).
//!
//! A small signed document Codeg can change without a release. Per native
//! agent kind it says which version the managed copy installs (`tested`),
//! which versions Codex and OpenCode may auto-upgrade to (`supported`), and
//! which versions are marked broken: the kill switch. Everything static (models, featured
//! order, the floor) stays in the [catalog](super::catalog); fields are added
//! here only when a real CLI needs one.
//!
//! # Format
//!
//! The envelope (the remote asset and the disk cache) is JSON:
//!
//! ```json
//! {"payload": "<base64url>", "signature": "<base64url>"}
//! ```
//!
//! `payload` is the payload's bytes; `signature` is a raw 64-byte Ed25519
//! signature over exactly those bytes. Both are base64url, with or without
//! `=` padding. The payload:
//!
//! ```json
//! {
//!   "schema_version": 1,
//!   "sequence": 7,
//!   "updated_at": "2026-12-21T00:00:00Z",
//!   "agents": {
//!     "codex": [
//!       {
//!         "codeg": ">=0.56.0",
//!         "tested": "0.179.0",
//!         "supported": ">=0.166.0, <=0.179.0",
//!         "broken": ["0.178.1", ">=0.180.0, <0.180.2"]
//!       }
//!     ]
//!   }
//! }
//! ```
//!
//! - `agents` is keyed by the agent kind's wire name
//!   ([`AgentType::as_wire`](codeg_protocol::models::AgentType::as_wire)).
//!   For each kind, the **first rule whose `codeg` range contains the
//!   running Codeg version** applies; a rule without `codeg` applies to every
//!   version.
//! - Ranges are `semver` requirements. A `broken` entry is first read as an
//!   exact version and only then as a range, so `"2.1.300"` is that version
//!   alone; a range spells its operators (`"^2.1.300"`,
//!   `">=2.1.310, <2.1.312"`). A pre-release is broken only when listed
//!   exactly (`"0.180.0-alpha.1"`); no range marks one.
//! - Unknown fields are ignored everywhere, so a field added later doesn't
//!   break older Codeg versions. A kind this Codeg doesn't know is skipped; a
//!   kind whose rule list doesn't parse is dropped alone, and the other kinds
//!   are kept.
//! - The envelope is at most 256 KiB and the payload at most 128 KiB, checked
//!   before parsing. A `schema_version` newer than this Codeg reads makes the
//!   whole manifest ignored. `sequence` must be at least 1.
//!
//! # Sources
//!
//! - **Bundled:** `bundled.json`, the plain payload compiled in and trusted
//!   as part of the signed app binary. The publish workflow signs this same
//!   file, so there is one source of truth.
//! - **Disk cache:** the last remote envelope that took effect, stored
//!   verbatim at the path the caller passes and re-verified on every load. A
//!   cache that doesn't verify is ignored.
//! - **Remote:** [`REMOTE_URL`], the `compat-manifest.json` asset of the
//!   fixed-tag pre-release `agent-manifest`
//!   (`.github/workflows/agent-manifest-publish.yml`).
//!
//! The manifest in force is the valid one with the highest `sequence`. A
//! fetched manifest with a lower sequence is a rollback and is rejected; an
//! equal one changes nothing. Only a fetched manifest that takes effect is
//! written to the cache. Startup never waits on the network.
//!
//! # Keys
//!
//! Any key in [`PINNED_KEYS`] may sign. To rotate, ship the `next` key in a
//! release, switch the signer to it once that release is out, then add the
//! following `next` in a later release.
//!
//! # API
//!
//! - [`ManifestStore::load`]`(cache_path, PINNED_KEYS)` at startup: bundled
//!   and cache, synchronous, no network, never fails.
//!   [`ManifestStore::current`] is the manifest in force;
//!   [`ManifestStore::subscribe`] fires only when its sequence rises.
//! - [`ManifestStore::spawn_refresh_loop`]`(client, every)` fetches
//!   [`REMOTE_URL`] a short while after startup and then every `every`,
//!   logging failures; [`ManifestStore::refresh`] is one fetch, returning
//!   [`RefreshOutcome`].
//! - [`CompatManifest::compat`]`(kind, version)` → [`Compat`]: `Broken`
//!   wins; `Supported` / `Unsupported` only where the rule has a `supported`
//!   range; no rule, no range, a pre-release that isn't listed exactly in
//!   `broken`, or a version that isn't strictly `X.Y.Z[-pre]` → `Unknown`.
//!   [`CompatManifest::is_broken`] is `compat == Broken`;
//!   [`CompatManifest::tested_version`] is the rule's `tested`, else the
//!   catalog's.
//! - Consumers: install and upgrade install the managed copy at
//!   `tested_version`, never pick a broken version, and auto-upgrade Codex and
//!   OpenCode only to `Supported` versions (§4). Readiness maps `Broken` to
//!   `BlockReason::Broken` and a newer version that isn't eligible to
//!   `Advisory::HeldBack`.
//!
//! Publishing and the kill-switch procedure: `scripts/agent-schema-diff/README.md`.

mod envelope;
mod payload;
mod store;

#[cfg(test)]
mod tests;

pub use envelope::RejectReason;
pub use payload::{AgentRule, Compat, CompatManifest};
pub use store::{ManifestError, ManifestStore, RefreshOutcome};

/// Where Codeg fetches the signed manifest.
pub const REMOTE_URL: &str =
    "https://github.com/spacering-net/codeg/releases/download/agent-manifest/compat-manifest.json";

/// The Ed25519 public keys a manifest may be signed with: `current`, then
/// `next`. Keep `.github/workflows/agent-manifest-publish.yml` in step.
pub const PINNED_KEYS: &[[u8; 32]] = &[
    // current
    hex_key("ed5e859715a46859da9956fcb5201f21c4f16dd0d9971ad4da4d386622d3e3cb"),
    // next
    hex_key("1c21953344dbe94a59898a6ef5143b93c6a93285668d8bd1fbd484ee9a827a2c"),
];

/// The newest payload layout this Codeg reads.
const SCHEMA_VERSION: u64 = 1;

/// The largest envelope accepted, checked before parsing.
const MAX_ENVELOPE_BYTES: usize = 256 * 1024;

/// The largest decoded payload accepted, checked before parsing.
const MAX_PAYLOAD_BYTES: usize = 128 * 1024;

/// A 32-byte key from 64 lowercase hex digits, at compile time.
const fn hex_key(hex: &str) -> [u8; 32] {
    let digits = hex.as_bytes();
    assert!(digits.len() == 64, "a public key is 64 hex digits");
    let mut key = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        key[i] = (hex_digit(digits[2 * i]) << 4) | hex_digit(digits[2 * i + 1]);
        i += 1;
    }
    key
}

const fn hex_digit(digit: u8) -> u8 {
    match digit {
        b'0'..=b'9' => digit - b'0',
        b'a'..=b'f' => digit - b'a' + 10,
        _ => panic!("a public key is lowercase hex"),
    }
}
