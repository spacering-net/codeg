//! The envelope, the payload rules and verdicts, and the store's sources. No
//! network and no real home: each store caches into a temp dir, and fetched
//! bytes go through `accept_envelope`, the fetch path's last step.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::engine::general_purpose::URL_SAFE;
use base64::Engine as _;
use codeg_protocol::models::AgentType;
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use semver::{Version, VersionReq};
use serde_json::{json, Value};

use super::envelope::{self, BASE64URL};
use super::payload::{codeg_version, BUNDLED};
use super::*;
use crate::agents::catalog;

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

/// A test key from a fixed seed; never a real private key.
fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

/// The public halves of `keys`, as the store takes them.
fn pinned(keys: &[&SigningKey]) -> &'static [[u8; 32]] {
    let keys: Vec<[u8; 32]> = keys
        .iter()
        .map(|key| key.verifying_key().to_bytes())
        .collect();
    Box::leak(keys.into_boxed_slice())
}

/// An envelope with `payload` signed by `key`, unpadded base64url.
fn seal(key: &SigningKey, payload: &[u8]) -> Vec<u8> {
    seal_with(key, payload, json!({}))
}

/// [`seal`] with `extra` fields added to the envelope.
fn seal_with(key: &SigningKey, payload: &[u8], extra: Value) -> Vec<u8> {
    let mut sealed = json!({
        "payload": BASE64URL.encode(payload),
        "signature": BASE64URL.encode(key.sign(payload).to_bytes()),
    });
    if let (Some(fields), Value::Object(extra)) = (sealed.as_object_mut(), extra) {
        fields.extend(extra);
    }
    to_bytes(&sealed)
}

/// The cache file's bytes.
fn cache_bytes(path: &Path) -> Vec<u8> {
    fs::read(path).expect("the cache")
}

fn to_bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("serializable")
}

/// A schema-1 payload.
fn payload(sequence: u64, agents: Value) -> Vec<u8> {
    to_bytes(&json!({ "schema_version": 1, "sequence": sequence, "agents": agents }))
}

/// A payload parsed for Codeg `codeg`.
fn parse_for(codeg: &str, value: Value) -> CompatManifest {
    let codeg = Version::parse(codeg).expect("a version");
    CompatManifest::from_payload(&to_bytes(&value), &codeg).expect("a valid payload")
}

/// A payload with one rule for `kind`, parsed for the running Codeg.
fn with_rule(kind: &str, rule: Value) -> CompatManifest {
    let bytes = payload(1, json!({ kind: [rule] }));
    CompatManifest::from_payload(&bytes, codeg_version()).expect("a valid payload")
}

fn bundled_sequence() -> u64 {
    CompatManifest::bundled().sequence
}

/// A store caching into `dir`, and its cache path (in a directory that
/// doesn't exist yet).
fn store_in(
    dir: &tempfile::TempDir,
    keys: &'static [[u8; 32]],
) -> (Arc<ManifestStore>, PathBuf) {
    let path = dir.path().join("manifest").join("compat-manifest.json");
    (ManifestStore::load(path.clone(), keys), path)
}

/// The names in the cache's directory.
fn files_beside(path: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(path.parent().expect("a parent"))
        .expect("the cache directory")
        .map(|entry| entry.expect("an entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

// ---------------------------------------------------------------------------
// keys and the envelope
// ---------------------------------------------------------------------------

#[test]
fn pinned_keys_are_the_published_ones_and_valid() {
    let decode = |hex: &str| -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex"))
            .collect()
    };
    let pinned: Vec<Vec<u8>> = PINNED_KEYS.iter().map(|key| key.to_vec()).collect();
    assert_eq!(
        pinned,
        [
            decode("ed5e859715a46859da9956fcb5201f21c4f16dd0d9971ad4da4d386622d3e3cb"),
            decode("1c21953344dbe94a59898a6ef5143b93c6a93285668d8bd1fbd484ee9a827a2c"),
        ]
    );
    for key in PINNED_KEYS {
        assert!(VerifyingKey::from_bytes(key).is_ok());
    }
}

#[test]
fn a_signed_envelope_verifies() {
    let signer = key(7);
    let bytes = payload(3, json!({}));
    assert_eq!(
        envelope::verify(&seal(&signer, &bytes), pinned(&[&signer])),
        Ok(bytes)
    );
}

#[test]
fn padded_base64url_is_accepted() {
    let signer = key(7);
    // 10 bytes and the 64-byte signature both end in `==` when padded.
    let bytes = b"0123456789";
    let sealed = to_bytes(&json!({
        "payload": URL_SAFE.encode(bytes),
        "signature": URL_SAFE.encode(signer.sign(bytes).to_bytes()),
    }));
    assert!(String::from_utf8_lossy(&sealed).contains("=="));
    assert_eq!(
        envelope::verify(&sealed, pinned(&[&signer])),
        Ok(bytes.to_vec())
    );
}

#[test]
fn a_tampered_payload_is_rejected() {
    let signer = key(7);
    let signature = signer.sign(&payload(3, json!({})));
    let sealed = to_bytes(&json!({
        "payload": BASE64URL.encode(payload(4, json!({}))),
        "signature": BASE64URL.encode(signature.to_bytes()),
    }));
    assert_eq!(
        envelope::verify(&sealed, pinned(&[&signer])),
        Err(RejectReason::BadSignature)
    );
}

#[test]
fn a_signature_by_another_key_is_rejected() {
    let sealed = seal(&key(9), &payload(3, json!({})));
    assert_eq!(
        envelope::verify(&sealed, pinned(&[&key(7)])),
        Err(RejectReason::BadSignature)
    );
}

#[test]
fn malformed_envelopes_are_rejected() {
    let signer = key(7);
    let keys = pinned(&[&signer]);
    let signature = BASE64URL.encode(signer.sign(b"{}").to_bytes());
    let cases = [
        b"not json".to_vec(),
        to_bytes(&json!({ "payload": BASE64URL.encode(b"{}") })),
        to_bytes(&json!({ "payload": "not base64url!", "signature": signature })),
        to_bytes(&json!({ "payload": BASE64URL.encode(b"{}"), "signature": "***" })),
        // Standard base64's alphabet isn't base64url.
        to_bytes(&json!({ "payload": "+/+/", "signature": signature })),
        // 63 bytes.
        to_bytes(&json!({
            "payload": BASE64URL.encode(b"{}"),
            "signature": BASE64URL.encode([0u8; 63]),
        })),
    ];
    for case in cases {
        let result = envelope::verify(&case, keys);
        assert!(
            matches!(result, Err(RejectReason::Malformed(_))),
            "{}: {result:?}",
            String::from_utf8_lossy(&case)
        );
    }
}

#[test]
fn an_oversized_body_is_rejected_before_parsing() {
    let signer = key(7);
    // Not even JSON: the size is checked first.
    let junk = vec![b' '; MAX_ENVELOPE_BYTES + 1];
    assert_eq!(
        envelope::verify(&junk, pinned(&[&signer])),
        Err(RejectReason::TooLarge)
    );
    // A valid envelope padded past the cap with an unknown field.
    let padding = json!({ "padding": "x".repeat(MAX_ENVELOPE_BYTES) });
    let sealed = seal_with(&signer, &payload(3, json!({})), padding);
    assert_eq!(
        envelope::verify(&sealed, pinned(&[&signer])),
        Err(RejectReason::TooLarge)
    );
}

#[test]
fn an_oversized_payload_is_rejected_before_parsing() {
    let signer = key(7);
    // Signed, but over the payload cap and not JSON: the size is checked
    // before the signature and the parse.
    let big = vec![b'x'; MAX_PAYLOAD_BYTES + 1];
    let sealed = seal(&signer, &big);
    assert!(sealed.len() <= MAX_ENVELOPE_BYTES);
    assert_eq!(
        envelope::verify(&sealed, pinned(&[&signer])),
        Err(RejectReason::TooLarge)
    );
    assert_eq!(
        CompatManifest::from_payload(&big, codeg_version()),
        Err(RejectReason::TooLarge)
    );
}

#[test]
fn the_next_key_may_sign_and_an_unknown_key_may_not() {
    let current = key(7);
    let next = key(8);
    let keys = pinned(&[&current, &next]);
    let bytes = payload(bundled_sequence() + 1, json!({}));
    assert_eq!(envelope::verify(&seal(&next, &bytes), keys), Ok(bytes.clone()));
    assert_eq!(
        envelope::verify(&seal(&key(9), &bytes), keys),
        Err(RejectReason::BadSignature)
    );

    let dir = tempfile::tempdir().expect("a temp dir");
    let (store, _) = store_in(&dir, keys);
    assert_eq!(
        store.accept_envelope(&seal(&next, &bytes)),
        RefreshOutcome::Updated {
            sequence: bundled_sequence() + 1
        }
    );
}

// ---------------------------------------------------------------------------
// the payload
// ---------------------------------------------------------------------------

#[test]
fn sequence_must_be_at_least_one() {
    for value in [
        json!({ "schema_version": 1, "sequence": 0, "agents": {} }),
        json!({ "schema_version": 1, "agents": {} }),
        json!({ "schema_version": 1, "sequence": -1, "agents": {} }),
    ] {
        let result = CompatManifest::from_payload(&to_bytes(&value), codeg_version());
        assert!(
            matches!(result, Err(RejectReason::InvalidPayload(_))),
            "{value}: {result:?}"
        );
    }
}

#[test]
fn a_newer_schema_version_is_ignored() {
    // Even when the rest of it no longer has the version 1 shape.
    let value = json!({ "schema_version": 2, "sequence": "seven", "agents": [] });
    assert_eq!(
        CompatManifest::from_payload(&to_bytes(&value), codeg_version()),
        Err(RejectReason::UnsupportedSchema(2))
    );
    let missing = json!({ "sequence": 3, "agents": {} });
    assert!(matches!(
        CompatManifest::from_payload(&to_bytes(&missing), codeg_version()),
        Err(RejectReason::InvalidPayload(_))
    ));

    let signer = key(7);
    let dir = tempfile::tempdir().expect("a temp dir");
    let (store, path) = store_in(&dir, pinned(&[&signer]));
    let newer = to_bytes(&json!({
        "schema_version": 2,
        "sequence": bundled_sequence() + 10,
        "agents": {},
    }));
    assert_eq!(
        store.accept_envelope(&seal(&signer, &newer)),
        RefreshOutcome::Rejected(RejectReason::UnsupportedSchema(2))
    );
    assert_eq!(store.current().sequence, bundled_sequence());
    assert!(!path.exists());
}

#[test]
fn unknown_fields_are_ignored() {
    let signer = key(7);
    let bytes = to_bytes(&json!({
        "schema_version": 1,
        "sequence": 4,
        "updated_at": "2026-12-21T08:30:00+08:00",
        "publisher": { "note": "added later" },
        "agents": {
            "codex": [{
                "tested": "0.179.0",
                "broken": ["0.178.1"],
                "sha256": { "darwin-arm64": "00" },
                "preferred": ">=0.170.0",
            }],
        },
    }));
    let sealed = seal_with(&signer, &bytes, json!({ "key_id": "current" }));
    let verified = envelope::verify(&sealed, pinned(&[&signer])).expect("verifies");
    let manifest = CompatManifest::from_payload(&verified, codeg_version()).expect("parses");
    assert_eq!(manifest.sequence, 4);
    assert_eq!(
        manifest.updated_at.map(|time| time.to_rfc3339()),
        Some("2026-12-21T00:30:00+00:00".to_owned())
    );
    let rule = manifest.rule_for(AgentType::Codex).expect("the codex rule");
    assert_eq!(rule.tested(), Some("0.179.0"));
    assert!(manifest.is_broken(AgentType::Codex, "0.178.1"));
}

#[test]
fn a_bad_rule_list_drops_only_that_agent() {
    let manifest = parse_for(
        "1.0.0",
        json!({
            "schema_version": 1,
            "sequence": 2,
            "updated_at": "not a date",
            "agents": {
                "codex": [{ "tested": "0.179.0" }, { "broken": ["not a version"] }],
                "claude_code": "oops",
                "gemini": [{ "supported": ">=x" }],
                "pi": [{ "tested": "1.10.0", "broken": ["1.9.0"] }],
                "no_such_agent": [{ "broken": ["1.0.0"] }],
                "custom:goose": [{ "broken": ["1.0.0"] }],
            },
        }),
    );
    assert_eq!(manifest.updated_at, None);
    assert!(manifest.rule_for(AgentType::Codex).is_none());
    assert!(manifest.rule_for(AgentType::ClaudeCode).is_none());
    assert!(manifest.rule_for(AgentType::Gemini).is_none());
    assert!(manifest.is_broken(AgentType::Pi, "1.9.0"));
    assert_eq!(manifest.compat(AgentType::Pi, "1.10.0"), Compat::Unknown);
    let goose = AgentType::custom("goose").expect("a custom id");
    assert!(manifest.rule_for(goose).is_none());
}

#[test]
fn the_first_rule_for_this_codeg_wins() {
    let value = json!({
        "schema_version": 1,
        "sequence": 1,
        "agents": {
            "codex": [
                { "codeg": "<0.10.0", "tested": "0.100.0" },
                { "codeg": ">=0.10.0, <1.0.0", "tested": "0.170.0" },
                { "tested": "0.179.0" },
                { "codeg": ">=0.10.0", "tested": "0.999.0" },
            ],
        },
    });
    let tested = |codeg: &str| {
        parse_for(codeg, value.clone())
            .rule_for(AgentType::Codex)
            .and_then(|rule| rule.tested().map(str::to_owned))
    };
    assert_eq!(tested("0.9.3").as_deref(), Some("0.100.0"));
    assert_eq!(tested("0.56.0").as_deref(), Some("0.170.0"));
    // No `codeg` range: every version, so it wins before the last rule.
    assert_eq!(tested("1.2.0").as_deref(), Some("0.179.0"));
}

#[test]
fn without_a_rule_for_this_codeg_the_catalog_decides() {
    let manifest = parse_for(
        "0.56.0",
        json!({
            "schema_version": 1,
            "sequence": 1,
            "agents": {
                "codex": [{ "codeg": "<0.10.0", "tested": "0.100.0", "broken": ["0.179.0"] }],
            },
        }),
    );
    assert!(manifest.rule_for(AgentType::Codex).is_none());
    assert_eq!(manifest.compat(AgentType::Codex, "0.179.0"), Compat::Unknown);
    assert_eq!(
        manifest.tested_version(AgentType::Codex),
        catalog::record(AgentType::Codex).and_then(|record| record.tested_version.clone())
    );
}

#[test]
fn broken_entries_are_exact_versions_unless_they_spell_a_range() {
    let manifest = with_rule(
        "claude_code",
        json!({ "broken": ["2.1.300", ">=2.1.310, <2.1.312", "^2.1.400"] }),
    );
    let broken = |version: &str| manifest.is_broken(AgentType::ClaudeCode, version);
    assert!(broken("2.1.300"));
    // The caret pitfall: "2.1.300" is that version alone, not ^2.1.300.
    assert!(!broken("2.1.301"));
    assert!(!broken("2.1.309"));
    assert!(broken("2.1.310"));
    assert!(broken("2.1.311"));
    assert!(!broken("2.1.312"));
    assert!(!broken("2.1.399"));
    assert!(broken("2.1.400"));
    assert!(broken("2.1.401"));
    assert!(broken("2.2.0"));
    assert!(!broken("3.0.0"));
}

#[test]
fn the_supported_range_grades_and_broken_wins() {
    let manifest = with_rule(
        "codex",
        json!({ "supported": ">=0.166.0, <=0.179.0", "broken": ["0.178.0"] }),
    );
    let compat = |version: &str| manifest.compat(AgentType::Codex, version);
    assert_eq!(compat("0.166.0"), Compat::Supported);
    assert_eq!(compat("0.179.0"), Compat::Supported);
    assert_eq!(compat("0.178.0"), Compat::Broken);
    assert_eq!(compat("0.165.9"), Compat::Unsupported);
    assert_eq!(compat("0.180.0"), Compat::Unsupported);

    let ungraded = with_rule("codex", json!({ "broken": ["0.178.0"] }));
    assert_eq!(ungraded.compat(AgentType::Codex, "0.179.0"), Compat::Unknown);
    assert_eq!(ungraded.compat(AgentType::Codex, "0.178.0"), Compat::Broken);
    // No rule for the kind at all.
    assert_eq!(ungraded.compat(AgentType::Gemini, "1.0.0"), Compat::Unknown);
}

#[test]
fn prerelease_and_junk_versions_are_unknown() {
    let manifest = with_rule(
        "codex",
        json!({
            "supported": ">=0.166.0, <=0.181.0",
            "broken": [">=0.0.0, <0.100.0", "0.180.0-alpha.1"],
        }),
    );
    let compat = |version: &str| manifest.compat(AgentType::Codex, version);
    // A pre-release inside the supported range isn't graded…
    assert_eq!(compat("0.180.0-alpha.2"), Compat::Unknown);
    // …but one listed exactly is broken.
    assert_eq!(compat("0.180.0-alpha.1"), Compat::Broken);
    // Not strictly X.Y.Z[-pre]: never broken, even where a range would
    // cover the number.
    for junk in [
        "", "latest", "v0.50.0", "0.50", "0.50.0 (codex)", " 0.50.0", "0.050.0", "0.50.0+build.1",
    ] {
        assert_eq!(compat(junk), Compat::Unknown, "{junk:?}");
        assert!(!manifest.is_broken(AgentType::Codex, junk), "{junk:?}");
    }
    assert_eq!(compat("0.50.0"), Compat::Broken);
}

#[test]
fn a_range_never_marks_a_prerelease_broken() {
    let range = ">=0.180.0-alpha.0, <0.181.0";
    // semver itself admits the pre-release: the range names one with the
    // same major.minor.patch.
    let prerelease = Version::parse("0.180.0-alpha.3").expect("a version");
    assert!(VersionReq::parse(range).expect("a range").matches(&prerelease));

    let manifest = with_rule(
        "codex",
        json!({
            "supported": ">=0.166.0, <=0.181.0",
            "broken": [range, "0.180.0-beta.1"],
        }),
    );
    let compat = |version: &str| manifest.compat(AgentType::Codex, version);
    // Only an exact entry marks a pre-release.
    assert_eq!(compat("0.180.0-alpha.3"), Compat::Unknown);
    assert!(!manifest.is_broken(AgentType::Codex, "0.180.0-alpha.3"));
    assert_eq!(compat("0.180.0-beta.1"), Compat::Broken);
    assert_eq!(compat("0.180.0-beta.2"), Compat::Unknown);
    // The same range still marks the releases it covers.
    assert_eq!(compat("0.180.0"), Compat::Broken);
    assert_eq!(compat("0.180.5"), Compat::Broken);
    assert_eq!(compat("0.181.0"), Compat::Supported);
}

// ---------------------------------------------------------------------------
// the bundled copy
// ---------------------------------------------------------------------------

#[test]
fn codeg_version_is_the_workspace_version() {
    assert_eq!(codeg_version().to_string(), env!("CARGO_PKG_VERSION"));
}

#[test]
fn the_bundled_manifest_parses_and_matches_the_catalog() {
    let parsed = CompatManifest::from_payload(BUNDLED.as_bytes(), codeg_version());
    let bundled = parsed.expect("bundled.json is a valid payload");
    assert_eq!(bundled, CompatManifest::bundled());
    assert!(bundled.sequence >= 1);
    assert!(BUNDLED.len() <= MAX_PAYLOAD_BYTES);
    let raw: Value = serde_json::from_str(BUNDLED).expect("JSON");
    assert_eq!(raw["schema_version"], json!(SCHEMA_VERSION));

    for kind in [AgentType::ClaudeCode, AgentType::Codex, AgentType::Pi] {
        let rule = bundled
            .rule_for(kind)
            .unwrap_or_else(|| panic!("no bundled rule for {kind:?}"));
        let record = catalog::record(kind).expect("a catalog record");
        let tested = rule.tested().expect("a tested version");
        assert_eq!(Some(tested), record.tested_version.as_deref(), "{kind:?}");
        assert_eq!(bundled.tested_version(kind).as_deref(), Some(tested));
        assert!(!bundled.is_broken(kind, tested), "{kind:?} {tested}");
        let floor = record.floor_version.as_deref().expect("a floor");
        assert!(!bundled.is_broken(kind, floor), "{kind:?} {floor}");
    }

    // Codex auto-upgrades only within floor..=tested.
    assert_eq!(bundled.compat(AgentType::Codex, "0.166.0"), Compat::Supported);
    assert_eq!(bundled.compat(AgentType::Codex, "0.180.0"), Compat::Supported);
    assert_eq!(bundled.compat(AgentType::Codex, "0.180.1"), Compat::Unsupported);

    // So does OpenCode, from the first version whose server Codeg can drive.
    let open_code = bundled.rule_for(AgentType::OpenCode).expect("a rule");
    let record = catalog::record(AgentType::OpenCode).expect("a catalog record");
    assert_eq!(open_code.tested(), record.tested_version.as_deref());
    for (version, verdict) in [
        ("2.6.5", Compat::Unsupported),
        ("2.6.6", Compat::Supported),
        ("2.6.7", Compat::Supported),
        ("2.6.8", Compat::Unsupported),
    ] {
        assert_eq!(bundled.compat(AgentType::OpenCode, version), verdict, "{version}");
    }

    // A kind without a bundled rule takes the catalog's tested version.
    assert!(bundled.rule_for(AgentType::Gemini).is_none());
    assert_eq!(
        bundled.tested_version(AgentType::Gemini),
        catalog::record(AgentType::Gemini).and_then(|record| record.tested_version.clone())
    );
}

// ---------------------------------------------------------------------------
// the store
// ---------------------------------------------------------------------------

#[test]
fn without_a_cache_the_bundled_copy_is_in_force() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let (store, path) = store_in(&dir, pinned(&[&key(7)]));
    assert_eq!(*store.current(), CompatManifest::bundled());
    assert!(!path.exists());
}

#[test]
fn a_cache_newer_than_the_bundled_copy_is_in_force_after_load() {
    let signer = key(7);
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("compat-manifest.json");
    let sequence = bundled_sequence() + 3;
    let bytes = payload(sequence, json!({ "pi": [{ "broken": ["1.6.0"] }] }));
    fs::write(&path, seal(&signer, &bytes)).expect("write the cache");

    let store = ManifestStore::load(path, pinned(&[&signer]));
    let current = store.current();
    assert_eq!(current.sequence, sequence);
    assert!(current.is_broken(AgentType::Pi, "1.6.0"));
}

#[test]
fn a_cache_that_does_not_verify_falls_back_to_the_bundled_copy() {
    let signer = key(7);
    let newer = payload(bundled_sequence() + 3, json!({}));
    let cases = [
        b"\x00corrupt".to_vec(),
        // Signed by a key that isn't pinned.
        seal(&key(9), &newer),
        // A schema this Codeg doesn't read.
        seal(
            &signer,
            &to_bytes(&json!({ "schema_version": 2, "sequence": bundled_sequence() + 3 })),
        ),
    ];
    for case in cases {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("compat-manifest.json");
        fs::write(&path, case).expect("write the cache");
        let store = ManifestStore::load(path, pinned(&[&signer]));
        assert_eq!(*store.current(), CompatManifest::bundled());
    }
}

#[test]
fn a_higher_sequence_takes_effect_and_is_cached_atomically() {
    let signer = key(7);
    let dir = tempfile::tempdir().expect("a temp dir");
    let (store, path) = store_in(&dir, pinned(&[&signer]));
    let sequence = bundled_sequence() + 1;
    let rules = json!({ "codex": [{ "broken": ["0.179.0"] }] });
    let sealed = seal(&signer, &payload(sequence, rules));

    assert_eq!(
        store.accept_envelope(&sealed),
        RefreshOutcome::Updated { sequence }
    );
    assert_eq!(store.current().sequence, sequence);
    assert!(store.current().is_broken(AgentType::Codex, "0.179.0"));
    // Verbatim, and no temporary file left beside it.
    assert_eq!(cache_bytes(&path), sealed);
    assert_eq!(files_beside(&path), ["compat-manifest.json"]);

    // A fresh load re-verifies the cache and keeps it in force.
    let reloaded = ManifestStore::load(path, pinned(&[&signer]));
    assert_eq!(reloaded.current().sequence, sequence);
}

#[test]
fn a_lower_sequence_is_a_rollback() {
    let signer = key(7);
    let dir = tempfile::tempdir().expect("a temp dir");
    let (store, path) = store_in(&dir, pinned(&[&signer]));
    let high = bundled_sequence() + 5;
    let low = bundled_sequence() + 2;
    let sealed_high = seal(&signer, &payload(high, json!({})));
    assert_eq!(
        store.accept_envelope(&sealed_high),
        RefreshOutcome::Updated { sequence: high }
    );
    assert_eq!(
        store.accept_envelope(&seal(&signer, &payload(low, json!({})))),
        RefreshOutcome::Rejected(RejectReason::Rollback {
            sequence: low,
            current: high
        })
    );
    assert_eq!(store.current().sequence, high);
    assert_eq!(cache_bytes(&path), sealed_high);
}

#[test]
fn an_equal_sequence_changes_nothing() {
    let signer = key(7);
    let dir = tempfile::tempdir().expect("a temp dir");
    let (store, path) = store_in(&dir, pinned(&[&signer]));
    let sequence = bundled_sequence() + 4;
    let first = seal(&signer, &payload(sequence, json!({ "pi": [{ "broken": ["1.6.0"] }] })));
    let second = seal(&signer, &payload(sequence, json!({ "pi": [{ "broken": ["1.7.0"] }] })));
    assert_eq!(
        store.accept_envelope(&first),
        RefreshOutcome::Updated { sequence }
    );
    assert_eq!(store.accept_envelope(&second), RefreshOutcome::Unchanged);
    assert!(store.current().is_broken(AgentType::Pi, "1.6.0"));
    assert!(!store.current().is_broken(AgentType::Pi, "1.7.0"));
    assert_eq!(cache_bytes(&path), first);

    // The bundled sequence itself is "unchanged" too, and writes nothing.
    let fresh_dir = tempfile::tempdir().expect("a temp dir");
    let (fresh, fresh_path) = store_in(&fresh_dir, pinned(&[&signer]));
    assert_eq!(
        fresh.accept_envelope(&seal(&signer, &payload(bundled_sequence(), json!({})))),
        RefreshOutcome::Unchanged
    );
    assert!(!fresh_path.exists());
}

#[test]
fn rejected_manifests_are_not_cached() {
    let signer = key(7);
    let dir = tempfile::tempdir().expect("a temp dir");
    let (store, path) = store_in(&dir, pinned(&[&signer]));
    let newer = payload(bundled_sequence() + 1, json!({}));
    for case in [seal(&key(9), &newer), b"{}".to_vec(), vec![b' '; MAX_ENVELOPE_BYTES + 1]] {
        assert!(matches!(
            store.accept_envelope(&case),
            RefreshOutcome::Rejected(_)
        ));
    }
    assert_eq!(store.current().sequence, bundled_sequence());
    assert!(!path.exists());
}

#[test]
fn subscribers_hear_only_a_rise() {
    let signer = key(7);
    let dir = tempfile::tempdir().expect("a temp dir");
    let (store, _) = store_in(&dir, pinned(&[&signer]));
    let mut updates = store.subscribe();
    assert!(!updates.has_changed().expect("the store is alive"));

    let first = bundled_sequence() + 1;
    store.accept_envelope(&seal(&signer, &payload(first, json!({}))));
    assert!(updates.has_changed().expect("the store is alive"));
    assert_eq!(updates.borrow_and_update().sequence, first);

    // Equal, lower, and invalid: no notification.
    store.accept_envelope(&seal(&signer, &payload(first, json!({}))));
    store.accept_envelope(&seal(&signer, &payload(bundled_sequence(), json!({}))));
    store.accept_envelope(&seal(&key(9), &payload(first + 5, json!({}))));
    assert!(!updates.has_changed().expect("the store is alive"));

    store.accept_envelope(&seal(&signer, &payload(first + 1, json!({}))));
    assert!(updates.has_changed().expect("the store is alive"));
    assert_eq!(updates.borrow_and_update().sequence, first + 1);
}
