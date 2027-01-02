//! Claude's release signature: the vendor's own files of 2.1.358, and what
//! differs from them.

use super::*;
use crate::runtime_store::openpgp::{dearmor, ReleaseKey};

/// The release manifest and its signature as the vendor publishes them.
pub(super) const MANIFEST: &[u8] =
    include_bytes!("../../../tests/recordings/claude/2.1.358/release/manifest.json");
pub(super) const SIGNATURE: &[u8] =
    include_bytes!("../../../tests/recordings/claude/2.1.358/release/manifest.json.sig");

/// A key made for these tests (its private part was thrown away), and the
/// same manifest signed with it. The signature begins with a zero byte, which
/// OpenPGP leaves out.
const OTHER_KEY: &str = "-----BEGIN PGP PUBLIC KEY BLOCK-----

mQENBGlVuQABCACa+ZDvsAC9LlpdWkUSSZX7ZN/uVy3b9A3PJxMX0GzLTj/tpzc9
eb880wQkCUyg+/TfiDUNNwVblKqn3Mm6gKngQgoj4fi6S2AnsKxMWLWHrF5Of3v4
7CLaoLdk8VgDzcyXF906hBBK6E0ECXEeIhwX0qLCS6uqwyAWmz1+dJ1Yi7+97In7
w/EU3WcEE4Izi0BDYe0tIkNLL6A2+SzRXfLO65ykvBJyo7mWrTbxHU1tdImIgxRm
0memzMgAe1D2R9XlDVVVi/9Un2lWJOp+rGpWJC1cHUTxJ+1ZRb+sUn3PkIL54XY7
KyJVw2l/3Hk0E+wxJbedaaLxEgCKGZhvpWOtABEBAAG0E05vdCB0aGUgcmVsZWFz
ZSBrZXk=
=6V1V
-----END PGP PUBLIC KEY BLOCK-----";
const OTHER_FINGERPRINT: &str = "32B3 87B6 F021 AEB8 8742 2858 3DEF 826A 7DE3 5856";
pub(super) const OTHER_SIGNATURE: &str = "-----BEGIN PGP SIGNATURE-----

iQEyBAABCgAdFiEEMrOHtvAhrriHQihYPe+Can3jWFYFAmlVuSgACgkQPe+Can3j
WFYqqgf4zrsQOnNZ57ACipnsDy6Ea4H3BWQWdt2pOK4zoXDmE9CNrrECBUvH2DIG
2hQW0lelGD9wS2bAqc9bpIqAgfBI7jCiT+a9MFfHl9djRpNrhTGgRWbM6RAzmvg0
G+Xj3FRDE1jDTCbwlTtRUEdX6ilnLKa1Dwpt2nTbyAXyrGr9RKkal+EPrX7L+3kP
QfF5pxrqRmfNin0+lvnYW6eeLdXiOlfgkAAkVwINlbsVeoo/IQzk7RbETO7Li5F1
rWuvUF9lGLMC3DfeIghKwAiBE50yNFxRkbfZCwIdqNN52/CRV99TYvybd0fNYEOK
EIY2+jFGWBC88iKpFVLqUN7EDDVO
=J/8f
-----END PGP SIGNATURE-----";

/// Checks `signature` over `data` as an install of Claude does.
fn check(data: &[u8], signature: &[u8]) -> Result<(), SignatureError> {
    let fingerprint = Cli::Claude.release_sources().signing_key.unwrap();
    ReleaseKey::CLAUDE.verify(data, signature, &fingerprint)
}

/// The vendor's signature without its armor.
fn binary_signature() -> Vec<u8> {
    let text = std::str::from_utf8(SIGNATURE).unwrap();
    let bytes = dearmor(text, "SIGNATURE").unwrap();
    assert_eq!(bytes.len(), 566);
    bytes
}

fn assert_unreadable(signature: &[u8], what: &str) {
    let answer = check(MANIFEST, signature);
    assert!(
        matches!(answer, Err(SignatureError::Unreadable(_))),
        "{what}: {answer:?}"
    );
}

#[test]
fn the_catalog_s_key_signed_the_vendor_s_manifest() {
    assert_eq!(check(MANIFEST, SIGNATURE), Ok(()));
    // Without the armor, and with the line ends of another system.
    assert_eq!(check(MANIFEST, &binary_signature()), Ok(()));
    let text = String::from_utf8(SIGNATURE.to_vec()).unwrap();
    let windows = text.replace('\n', "\r\n");
    assert_eq!(check(MANIFEST, windows.as_bytes()), Ok(()));
}

#[test]
fn one_changed_byte_is_refused() {
    for at in (0..MANIFEST.len()).step_by(97) {
        let mut manifest = MANIFEST.to_vec();
        manifest[at] ^= 1;
        assert_eq!(
            check(&manifest, SIGNATURE),
            Err(SignatureError::Mismatch),
            "byte {at} of the manifest"
        );
    }

    let signature = binary_signature();
    // All but the signed number; bytes 40 to 51, the key's short id and the
    // start of the hash, aren't signed and aren't used.
    for at in (0..40).chain(52..54) {
        let mut changed = signature.clone();
        changed[at] ^= 1;
        assert!(
            check(MANIFEST, &changed).is_err(),
            "byte {at} of the signature"
        );
    }
    // The time it says it was made, and the signed number.
    for at in [36, 54, 300, 565] {
        let mut changed = signature.clone();
        changed[at] ^= 1;
        assert_eq!(
            check(MANIFEST, &changed),
            Err(SignatureError::Mismatch),
            "byte {at} of the signature"
        );
    }
}

#[test]
fn another_key_is_told_apart_from_a_signature_that_does_not_fit() {
    // Sound, but by a key this Codeg doesn't know.
    let signature = OTHER_SIGNATURE.as_bytes();
    let its_key = ReleaseKey(OTHER_KEY);
    assert_eq!(its_key.verify(MANIFEST, signature, OTHER_FINGERPRINT), Ok(()));
    let answer = check(MANIFEST, signature);
    let Err(SignatureError::Unsupported(why)) = &answer else {
        panic!("{answer:?}");
    };
    assert!(
        why.contains("32B387B6F021AEB8874228583DEF826A7DE35856"),
        "{why}"
    );

    // A key that isn't the one the catalog names is never used.
    let answer = ReleaseKey::CLAUDE.verify(MANIFEST, signature, OTHER_FINGERPRINT);
    assert!(
        matches!(answer, Err(SignatureError::Unsupported(_))),
        "{answer:?}"
    );
}

#[test]
fn a_signature_of_another_kind_asks_for_a_newer_codeg() {
    // The version, the type, the key algorithm, the hash algorithm; and an
    // unknown critical subpacket in place of the time it was made.
    for (at, value) in [(3, 6), (4, 1), (5, 22), (6, 8), (33, 0x84)] {
        let mut signature = binary_signature();
        signature[at] = value;
        let answer = check(MANIFEST, &signature);
        assert!(
            matches!(answer, Err(SignatureError::Unsupported(_))),
            "byte {at}: {answer:?}"
        );
    }
}

#[test]
fn what_is_no_signature_is_unreadable() {
    assert_unreadable(b"", "nothing");
    assert_unreadable(b"<html>Sign in to use the hotel's Wi-Fi</html>", "a page");
    assert_unreadable(OTHER_KEY.as_bytes(), "a key");
    assert_unreadable(&[0xff; 64], "a length past the end");
    assert_unreadable("-".repeat(1024 * 1024).as_bytes(), "a large file");

    let whole = binary_signature();
    assert_unreadable(&whole.repeat(2), "two of them");
    for end in 0..whole.len() {
        assert_unreadable(&whole[..end], &format!("the first {end} bytes"));
        // The same with a header that says it is that short.
        let mut short = whole[..end].to_vec();
        if let Some(length) = end.checked_sub(3) {
            short[1..3].copy_from_slice(&(length as u16).to_be_bytes());
            assert_unreadable(&short, &format!("a body of {length} bytes"));
        }
    }
    let armored = SIGNATURE.trim_ascii_end();
    for end in 0..armored.len() {
        assert_unreadable(&armored[..end], &format!("the first {end} characters"));
    }
}
