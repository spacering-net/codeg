//! SRN relay tokens: compact JWS signed with EdDSA (Ed25519), verified
//! against the SpaceRing JWKS.
//!
//! Only what the protocol needs is implemented, on purpose: `alg` must be
//! exactly `EdDSA`, `kid` is required, any `crit` is rejected, and `typ`,
//! when present, must be `JWT` (in any letter case).

use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::codec::{b64u_decode, b64u_decode_array, is_valid_host_id};
use crate::consts::{
    MAX_TOKEN_LEN, PAIR_TICKET_AUDIENCE, PAIR_TICKET_JTI_MAX_LEN, PAIR_TICKET_MAX_LIFETIME_SECS,
    SRN_TOKEN_AUDIENCE, TOKEN_CLOCK_SKEW_SECS, TOKEN_MAX_LIFETIME_SECS,
};
use crate::identity::verify_ed25519;
use crate::noise::is_small_order_x25519;
use crate::wire::Limits;

/// Largest `iat`, `exp` and `lim.bps` accepted: JavaScript's
/// `Number.MAX_SAFE_INTEGER`, the bound the Shell's verifier applies, so a
/// token is valid in both or in neither.
const MAX_CLAIM_INT: i64 = (1 << 53) - 1;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TokenError {
    #[error("malformed token")]
    Malformed,
    #[error("unsupported token algorithm")]
    UnsupportedAlg,
    #[error("token header has no key id")]
    MissingKid,
    #[error("token header has critical extensions")]
    Crit,
    #[error("unsupported token type")]
    BadType,
    #[error("unknown token key id")]
    UnknownKid,
    #[error("bad token signature")]
    BadSignature,
    #[error("malformed token claims")]
    BadClaims,
    #[error("token issuer mismatch")]
    BadIssuer,
    #[error("token audience mismatch")]
    BadAudience,
    #[error("token expired")]
    Expired,
    #[error("token not yet valid")]
    NotYetValid,
    #[error("token lifetime too long")]
    LifetimeTooLong,
}

impl TokenError {
    /// Fine-grained code (used by the shared test vectors).
    pub fn code(&self) -> &'static str {
        match self {
            TokenError::Malformed => "malformed",
            TokenError::UnsupportedAlg => "bad_alg",
            TokenError::MissingKid => "missing_kid",
            TokenError::Crit => "crit",
            TokenError::BadType => "bad_typ",
            TokenError::UnknownKid => "unknown_kid",
            TokenError::BadSignature => "bad_signature",
            TokenError::BadClaims => "bad_claims",
            TokenError::BadIssuer => "bad_issuer",
            TokenError::BadAudience => "bad_audience",
            TokenError::Expired => "token_expired",
            TokenError::NotYetValid => "not_yet_valid",
            TokenError::LifetimeTooLong => "lifetime_too_long",
        }
    }

    /// Code for a relay `error` frame: `token_expired` or `bad_token`. Both
    /// close with 4401; the details stay in the relay's logs.
    pub fn wire_code(&self) -> &'static str {
        match self {
            TokenError::Expired => crate::consts::code::TOKEN_EXPIRED,
            _ => crate::consts::code::BAD_TOKEN,
        }
    }
}

/// `GET /.well-known/codeg-relay/jwks.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Jwks {
    pub keys: Vec<Jwk>,
}

/// One JWKS entry. Fields that other key types lack default to empty so a JWKS
/// carrying additional key types still parses; such keys never match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Jwk {
    pub kty: String,
    #[serde(default)]
    pub crv: String,
    #[serde(default)]
    pub x: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alg: Option<String>,
    #[serde(default, rename = "use", skip_serializing_if = "Option::is_none")]
    pub use_: Option<String>,
}

impl Jwk {
    /// The JWK of an Ed25519 verifying key.
    pub fn ed25519(kid: &str, key: &VerifyingKey) -> Jwk {
        Jwk {
            kty: "OKP".into(),
            crv: "Ed25519".into(),
            x: crate::codec::b64u_encode(key.as_bytes()),
            kid: Some(kid.into()),
            alg: Some("EdDSA".into()),
            use_: Some("sig".into()),
        }
    }

    fn ed25519_key(&self) -> Option<VerifyingKey> {
        if self.kty != "OKP"
            || self.crv != "Ed25519"
            || self.alg.as_deref().is_some_and(|alg| alg != "EdDSA")
            || self.use_.as_deref().is_some_and(|use_| use_ != "sig")
        {
            return None;
        }
        let x = b64u_decode_array::<32>(&self.x).ok()?;
        VerifyingKey::from_bytes(&x).ok()
    }
}

impl Jwks {
    /// The usable Ed25519 key with this `kid`, if any.
    pub fn find(&self, kid: &str) -> Option<VerifyingKey> {
        self.keys
            .iter()
            .filter(|key| key.kid.as_deref() == Some(kid))
            .find_map(Jwk::ed25519_key)
    }
}

/// `aud` as JWT allows it: a string or an array of strings. A relay token
/// must carry the single string `codeg-relay`; an array is rejected as
/// malformed claims even when it contains that value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Audience {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayClaims {
    pub iss: String,
    pub aud: Audience,
    /// The SpaceRing account, as a canonical decimal `u64` (no sign, no
    /// leading zeros).
    pub sub: String,
    /// The `hostId` the token was issued for; must be a well-formed `hostId`.
    pub hid: String,
    /// `free` or `paid` today; other values pass through unchanged.
    pub tier: String,
    pub lim: Limits,
    pub iat: i64,
    pub exp: i64,
    pub jti: String,
}

struct Parts<'a> {
    signing_input: &'a str,
    header: Map<String, Value>,
    claims: Map<String, Value>,
    signature: Vec<u8>,
}

/// The three parts of a compact JWS: the header and the claims must each be
/// base64url of a JSON object and the signature base64url, or the token is
/// [`TokenError::Malformed`] (the order the Shell's verifier checks in).
fn split(token: &str) -> Result<Parts<'_>, TokenError> {
    if token.len() > MAX_TOKEN_LEN {
        return Err(TokenError::Malformed);
    }
    let mut pieces = token.split('.');
    let (Some(header_b64), Some(payload_b64), Some(signature_b64), None) =
        (pieces.next(), pieces.next(), pieces.next(), pieces.next())
    else {
        return Err(TokenError::Malformed);
    };
    let header_json = b64u_decode(header_b64).map_err(|_| TokenError::Malformed)?;
    let header: Map<String, Value> =
        serde_json::from_slice(&header_json).map_err(|_| TokenError::Malformed)?;
    let claims_json = b64u_decode(payload_b64).map_err(|_| TokenError::Malformed)?;
    let claims: Map<String, Value> =
        serde_json::from_slice(&claims_json).map_err(|_| TokenError::Malformed)?;
    let signature = b64u_decode(signature_b64).map_err(|_| TokenError::Malformed)?;
    let signing_input = &token[..header_b64.len() + 1 + payload_b64.len()];
    Ok(Parts {
        signing_input,
        header,
        claims,
        signature,
    })
}

/// The `kid` of a token's header without verifying anything, so a relay can
/// refetch the JWKS when it meets an unknown key.
pub fn token_kid(token: &str) -> Option<String> {
    let parts = split(token).ok()?;
    parts.header.get("kid")?.as_str().map(str::to_owned)
}

/// Whether `sub` is a SpaceRing number in canonical decimal form.
fn is_valid_subject(sub: &str) -> bool {
    sub.parse::<u64>()
        .is_ok_and(|number| number.to_string() == sub)
}

/// Verifies an SRN relay token (protocol §8.2): EdDSA signature by the JWKS
/// key `kid`, well-formed claims (`sub` a canonical decimal, `hid` a valid
/// `hostId`, `aud` a single string, `iat`, `exp` and `lim.bps` in
/// `0..=2^53-1`), `iss == issuer`, `aud == "codeg-relay"`,
/// `iat - 60 ≤ now < exp + 60` and `0 < exp - iat ≤ 21600`. The caller still
/// checks `hid` against the authenticated `hostId`.
pub fn verify_relay_token(
    token: &str,
    jwks: &Jwks,
    issuer: &str,
    now: i64,
) -> Result<RelayClaims, TokenError> {
    let claims = verified_claims(token, jwks)?;
    let claims: RelayClaims =
        serde_json::from_value(Value::Object(claims)).map_err(|_| TokenError::BadClaims)?;
    let Audience::One(aud) = &claims.aud else {
        return Err(TokenError::BadClaims);
    };
    if !is_valid_subject(&claims.sub) || !is_valid_host_id(&claims.hid) {
        return Err(TokenError::BadClaims);
    }
    if !i64::try_from(claims.lim.bps).is_ok_and(in_claim_range) {
        return Err(TokenError::BadClaims);
    }
    check_times_and_audience(
        &claims.iss,
        aud,
        claims.iat,
        claims.exp,
        Expected {
            issuer,
            audience: SRN_TOKEN_AUDIENCE,
            max_lifetime: TOKEN_MAX_LIFETIME_SECS,
            now,
        },
    )?;
    Ok(claims)
}

fn in_claim_range(n: i64) -> bool {
    (0..=MAX_CLAIM_INT).contains(&n)
}

struct Expected<'a> {
    issuer: &'a str,
    audience: &'a str,
    max_lifetime: i64,
    now: i64,
}

/// The checks every SpaceRing JWS shares once its claims parsed, in the
/// order the Shell's verifier makes them.
fn check_times_and_audience(
    iss: &str,
    aud: &str,
    iat: i64,
    exp: i64,
    expected: Expected<'_>,
) -> Result<(), TokenError> {
    if !in_claim_range(iat) || !in_claim_range(exp) {
        return Err(TokenError::BadClaims);
    }
    if iss != expected.issuer {
        return Err(TokenError::BadIssuer);
    }
    if aud != expected.audience {
        return Err(TokenError::BadAudience);
    }
    if exp <= iat {
        return Err(TokenError::BadClaims);
    }
    if exp.saturating_sub(iat) > expected.max_lifetime {
        return Err(TokenError::LifetimeTooLong);
    }
    if expected.now < iat.saturating_sub(TOKEN_CLOCK_SKEW_SECS) {
        return Err(TokenError::NotYetValid);
    }
    if expected.now >= exp.saturating_add(TOKEN_CLOCK_SKEW_SECS) {
        return Err(TokenError::Expired);
    }
    Ok(())
}

/// The claims of a compact JWS whose header follows the rules of §8.2 and
/// whose EdDSA signature verifies with the JWKS key `kid`.
fn verified_claims(token: &str, jwks: &Jwks) -> Result<Map<String, Value>, TokenError> {
    let parts = split(token)?;
    let header = &parts.header;
    if header.get("alg").and_then(Value::as_str) != Some("EdDSA") {
        return Err(TokenError::UnsupportedAlg);
    }
    let kid = match header.get("kid") {
        Some(Value::String(kid)) if !kid.is_empty() => kid,
        _ => return Err(TokenError::MissingKid),
    };
    if header.contains_key("crit") {
        return Err(TokenError::Crit);
    }
    match header.get("typ") {
        None => {}
        Some(Value::String(typ)) if typ.eq_ignore_ascii_case("JWT") => {}
        Some(_) => return Err(TokenError::BadType),
    }
    let key = jwks.find(kid).ok_or(TokenError::UnknownKid)?;
    let signature =
        <[u8; 64]>::try_from(parts.signature.as_slice()).map_err(|_| TokenError::BadSignature)?;
    if !verify_ed25519(key.as_bytes(), parts.signing_input.as_bytes(), &signature) {
        return Err(TokenError::BadSignature);
    }
    Ok(parts.claims)
}

/// The claims of an SRN pairing ticket (§8.5): SpaceRing's leave for the
/// Device holding the X25519 key `dpk` to ask the Host `hid` of the account
/// `sub` for pairing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairTicketClaims {
    pub iss: String,
    pub aud: Audience,
    /// The SpaceRing account, as a canonical decimal `u64`.
    pub sub: String,
    /// The `hostId` the ticket lets the Device pair with.
    pub hid: String,
    /// b64u of the Device's X25519 static public key (32 bytes).
    pub dpk: String,
    pub iat: i64,
    pub exp: i64,
    /// Single use: a relay and a Host each refuse a `jti` seen before.
    pub jti: String,
}

impl PairTicketClaims {
    /// The Device's X25519 static public key.
    pub fn device_key(&self) -> [u8; 32] {
        // Checked when the ticket was verified.
        b64u_decode_array::<32>(&self.dpk).unwrap_or_default()
    }
}

/// Verifies an SRN pairing ticket (§8.5): the header and signature rules of
/// §8.2, then `sub` a canonical decimal, `hid` a valid `hostId`, `dpk` an
/// X25519 public key that is not of small order, `jti` 1–64 base64url
/// characters, `aud == "codeg-relay-pair"` (a single string),
/// `iat - 60 ≤ now < exp + 60` and `0 < exp - iat ≤ 300`. The caller still
/// checks `hid`, `sub` and `dpk` against what it knows, and `jti` against
/// the tickets it has seen.
pub fn verify_pair_ticket(
    token: &str,
    jwks: &Jwks,
    issuer: &str,
    now: i64,
) -> Result<PairTicketClaims, TokenError> {
    let claims = verified_claims(token, jwks)?;
    let claims: PairTicketClaims =
        serde_json::from_value(Value::Object(claims)).map_err(|_| TokenError::BadClaims)?;
    let Audience::One(aud) = &claims.aud else {
        return Err(TokenError::BadClaims);
    };
    if !is_valid_subject(&claims.sub) || !is_valid_host_id(&claims.hid) {
        return Err(TokenError::BadClaims);
    }
    if !b64u_decode_array::<32>(&claims.dpk).is_ok_and(|key| !is_small_order_x25519(&key)) {
        return Err(TokenError::BadClaims);
    }
    let jti_ok = !claims.jti.is_empty()
        && claims.jti.len() <= PAIR_TICKET_JTI_MAX_LEN
        && claims
            .jti
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !jti_ok {
        return Err(TokenError::BadClaims);
    }
    check_times_and_audience(
        &claims.iss,
        aud,
        claims.iat,
        claims.exp,
        Expected {
            issuer,
            audience: PAIR_TICKET_AUDIENCE,
            max_lifetime: PAIR_TICKET_MAX_LIFETIME_SECS,
            now,
        },
    )?;
    Ok(claims)
}

/// Signs a compact JWS with an arbitrary header (tests build malformed
/// headers with it).
#[cfg(any(test, feature = "test-utils"))]
pub fn sign_compact(header: &Value, payload: &[u8], key: &ed25519_dalek::SigningKey) -> String {
    use crate::codec::b64u_encode;
    use ed25519_dalek::Signer;

    let signing_input = format!(
        "{}.{}",
        b64u_encode(header.to_string()),
        b64u_encode(payload)
    );
    let signature = key.sign(signing_input.as_bytes());
    format!("{signing_input}.{}", b64u_encode(signature.to_bytes()))
}

/// Mints a pairing ticket the way SpaceRing does.
#[cfg(any(test, feature = "test-utils"))]
pub fn sign_pair_ticket(
    claims: &PairTicketClaims,
    kid: &str,
    key: &ed25519_dalek::SigningKey,
) -> String {
    let header = serde_json::json!({"alg": "EdDSA", "kid": kid, "typ": "JWT"});
    let payload = serde_json::to_vec(claims).unwrap_or_default();
    sign_compact(&header, &payload, key)
}

/// Mints a relay token the way SpaceRing does (`{"alg":"EdDSA","kid","typ":"JWT"}`).
#[cfg(any(test, feature = "test-utils"))]
pub fn sign_relay_token(
    claims: &RelayClaims,
    kid: &str,
    key: &ed25519_dalek::SigningKey,
) -> String {
    let header = serde_json::json!({"alg": "EdDSA", "kid": kid, "typ": "JWT"});
    let payload = serde_json::to_vec(claims).unwrap_or_default();
    sign_compact(&header, &payload, key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::b64u_encode;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;

    const ISSUER: &str = "https://spacering.net";
    const NOW: i64 = 1_800_000_000;

    fn key() -> SigningKey {
        SigningKey::from_bytes(&[11u8; 32])
    }

    fn jwks() -> Jwks {
        Jwks {
            keys: vec![
                Jwk {
                    kty: "RSA".into(),
                    crv: String::new(),
                    x: String::new(),
                    kid: Some("rsa".into()),
                    alg: Some("RS256".into()),
                    use_: Some("sig".into()),
                },
                Jwk::ed25519("k1", &key().verifying_key()),
            ],
        }
    }

    fn claims() -> RelayClaims {
        RelayClaims {
            iss: ISSUER.into(),
            aud: Audience::One("codeg-relay".into()),
            sub: "1234".into(),
            hid: "fvyrmqvxe2yeialcpsu7xlbs6u".into(),
            tier: "free".into(),
            lim: Limits {
                hosts: 2,
                devices: 4,
                conns: 4,
                bps: 2_097_152,
            },
            iat: NOW - 10,
            exp: NOW + 890,
            jti: "j1".into(),
        }
    }

    fn verify(token: &str) -> Result<RelayClaims, TokenError> {
        verify_relay_token(token, &jwks(), ISSUER, NOW)
    }

    fn with_header(header: Value) -> String {
        sign_compact(&header, &serde_json::to_vec(&claims()).unwrap(), &key())
    }

    #[test]
    fn valid_token() {
        let token = sign_relay_token(&claims(), "k1", &key());
        assert_eq!(verify(&token), Ok(claims()));
        assert_eq!(token_kid(&token).as_deref(), Some("k1"));

        // `tier` is opaque.
        let mut team = claims();
        team.tier = "team".into();
        let token = sign_relay_token(&team, "k1", &key());
        assert_eq!(verify(&token), Ok(team));

        // `typ` is optional.
        let token = with_header(json!({"alg":"EdDSA","kid":"k1"}));
        assert!(verify(&token).is_ok());
    }

    #[test]
    fn time_window() {
        let token = sign_relay_token(&claims(), "k1", &key());
        let at = |now| verify_relay_token(&token, &jwks(), ISSUER, now);
        let c = claims();
        assert!(at(c.iat - 60).is_ok());
        assert_eq!(at(c.iat - 61), Err(TokenError::NotYetValid));
        assert!(at(c.exp + 59).is_ok());
        assert_eq!(at(c.exp + 60), Err(TokenError::Expired));
        assert_eq!(TokenError::Expired.wire_code(), "token_expired");
        assert_eq!(TokenError::NotYetValid.wire_code(), "bad_token");

        let mut long = claims();
        long.exp = long.iat + TOKEN_MAX_LIFETIME_SECS + 1;
        let token = sign_relay_token(&long, "k1", &key());
        assert_eq!(verify(&token), Err(TokenError::LifetimeTooLong));
        // A 6-hour token (what SpaceRing issues) is the longest accepted.
        assert_eq!(TOKEN_MAX_LIFETIME_SECS, 21_600);
        long.exp = long.iat + TOKEN_MAX_LIFETIME_SECS;
        let token = sign_relay_token(&long, "k1", &key());
        assert!(verify(&token).is_ok());

        let mut inverted = claims();
        inverted.exp = inverted.iat;
        let token = sign_relay_token(&inverted, "k1", &key());
        assert_eq!(verify(&token), Err(TokenError::BadClaims));
    }

    #[test]
    fn integer_claims_stay_within_json_safe_range() {
        let mut fast = claims();
        fast.lim.bps = MAX_CLAIM_INT as u64;
        let token = sign_relay_token(&fast, "k1", &key());
        assert_eq!(verify(&token), Ok(fast.clone()));
        fast.lim.bps += 1;
        let token = sign_relay_token(&fast, "k1", &key());
        assert_eq!(verify(&token), Err(TokenError::BadClaims));

        let mut early = claims();
        early.iat = -1;
        early.exp = 3600;
        let token = sign_relay_token(&early, "k1", &key());
        let result = verify_relay_token(&token, &jwks(), ISSUER, 0);
        assert_eq!(result, Err(TokenError::BadClaims));

        let mut late = claims();
        late.exp = MAX_CLAIM_INT + 1;
        let token = sign_relay_token(&late, "k1", &key());
        assert_eq!(verify(&token), Err(TokenError::BadClaims));

        // The per-Host limits are u32, as in the Shell.
        let mut raw = serde_json::to_value(claims()).unwrap();
        raw["lim"]["hosts"] = json!(u64::from(u32::MAX) + 1);
        let header = json!({"alg":"EdDSA","kid":"k1","typ":"JWT"});
        let token = sign_compact(&header, &serde_json::to_vec(&raw).unwrap(), &key());
        assert_eq!(verify(&token), Err(TokenError::BadClaims));
    }

    #[test]
    fn issuer_and_audience() {
        let token = sign_relay_token(&claims(), "k1", &key());
        assert_eq!(
            verify_relay_token(&token, &jwks(), "https://evil.example", NOW),
            Err(TokenError::BadIssuer)
        );
        let mut wrong_aud = claims();
        wrong_aud.aud = Audience::One("codeg".into());
        let token = sign_relay_token(&wrong_aud, "k1", &key());
        assert_eq!(verify(&token), Err(TokenError::BadAudience));
        // `aud` must be the single string, not an array containing it.
        for many in [
            vec![],
            vec!["codeg-relay".to_owned()],
            vec!["other".to_owned(), "codeg-relay".to_owned()],
        ] {
            wrong_aud.aud = Audience::Many(many);
            let token = sign_relay_token(&wrong_aud, "k1", &key());
            assert_eq!(verify(&token), Err(TokenError::BadClaims));
        }
    }

    #[test]
    fn subject_and_host_id() {
        for sub in ["0", "1", "18446744073709551615"] {
            let mut c = claims();
            c.sub = sub.into();
            let token = sign_relay_token(&c, "k1", &key());
            assert_eq!(verify(&token), Ok(c), "{sub}");
        }
        for sub in [
            "",
            "01",
            "+1",
            "-1",
            " 1",
            "1.0",
            "1e3",
            "12a",
            "18446744073709551616",
        ] {
            let mut c = claims();
            c.sub = sub.into();
            let token = sign_relay_token(&c, "k1", &key());
            assert_eq!(verify(&token), Err(TokenError::BadClaims), "{sub:?}");
        }
        for hid in [
            "",
            "FVYRMQVXE2YEIALCPSU7XLBS6U",
            "fvyrmqvxe2yeialcpsu7xlbs6",
            "fvyrmqvxe2yeialcpsu7xlbs6ua",
            "fvyrmqvxe2yeialcpsu7xlbs61",
            // Non-zero trailing bits: not the canonical encoding of 16 bytes.
            "fvyrmqvxe2yeialcpsu7xlbs6v",
        ] {
            let mut c = claims();
            c.hid = hid.into();
            let token = sign_relay_token(&c, "k1", &key());
            assert_eq!(verify(&token), Err(TokenError::BadClaims), "{hid:?}");
        }
    }

    #[test]
    fn header_rules() {
        assert_eq!(
            verify(&with_header(json!({"alg":"HS256","kid":"k1","typ":"JWT"}))),
            Err(TokenError::UnsupportedAlg)
        );
        assert_eq!(
            verify(&with_header(json!({"alg":"none","kid":"k1"}))),
            Err(TokenError::UnsupportedAlg)
        );
        assert_eq!(
            verify(&with_header(json!({"kid":"k1"}))),
            Err(TokenError::UnsupportedAlg)
        );
        assert_eq!(
            verify(&with_header(json!({"alg":"EdDSA"}))),
            Err(TokenError::MissingKid)
        );
        assert_eq!(
            verify(&with_header(json!({"alg":"EdDSA","kid":7}))),
            Err(TokenError::MissingKid)
        );
        assert_eq!(
            verify(&with_header(json!({"alg":"EdDSA","kid":""}))),
            Err(TokenError::MissingKid)
        );
        assert_eq!(
            verify(&with_header(
                json!({"alg":"EdDSA","kid":"k1","crit":["exp"]})
            )),
            Err(TokenError::Crit)
        );
        assert_eq!(
            verify(&with_header(
                json!({"alg":"EdDSA","kid":"k1","typ":"at+jwt"})
            )),
            Err(TokenError::BadType)
        );
        assert_eq!(
            verify(&with_header(json!({"alg":"EdDSA","kid":"k1","typ":1}))),
            Err(TokenError::BadType)
        );
        // `typ` is compared without regard to letter case.
        for typ in ["jwt", "Jwt"] {
            let token = with_header(json!({"alg":"EdDSA","kid":"k1","typ":typ}));
            assert!(verify(&token).is_ok(), "{typ}");
        }
        assert_eq!(
            verify(&with_header(json!({"alg":"EdDSA","kid":"k9","typ":"JWT"}))),
            Err(TokenError::UnknownKid)
        );
        // A key id that exists only for another key type does not match.
        assert_eq!(
            verify(&with_header(json!({"alg":"EdDSA","kid":"rsa","typ":"JWT"}))),
            Err(TokenError::UnknownKid)
        );
        assert_eq!(
            token_kid(&with_header(json!({"alg":"EdDSA","kid":"k9"}))).as_deref(),
            Some("k9")
        );
    }

    #[test]
    fn tampering_and_garbage() {
        let token = sign_relay_token(&claims(), "k1", &key());
        let (input, signature) = token.rsplit_once('.').unwrap();
        let (header, _) = input.split_once('.').unwrap();

        let mut forged = claims();
        forged.lim.devices = 1000;
        let forged_payload = b64u_encode(serde_json::to_vec(&forged).unwrap());
        let tampered = format!("{header}.{forged_payload}.{signature}");
        assert_eq!(verify(&tampered), Err(TokenError::BadSignature));

        let other_key = SigningKey::from_bytes(&[12u8; 32]);
        let token_by_other = sign_relay_token(&claims(), "k1", &other_key);
        assert_eq!(verify(&token_by_other), Err(TokenError::BadSignature));

        assert_eq!(
            verify(&format!("{input}.{}", b64u_encode([0u8; 63]))),
            Err(TokenError::BadSignature)
        );
        assert_eq!(verify(""), Err(TokenError::Malformed));
        assert_eq!(verify("a.b"), Err(TokenError::Malformed));
        assert_eq!(verify(&format!("{token}.x")), Err(TokenError::Malformed));
        assert_eq!(verify("!!.e30.AA"), Err(TokenError::Malformed));
        assert_eq!(
            verify(&format!("{}.e30.AA", b64u_encode("[1]"))),
            Err(TokenError::Malformed)
        );
        assert_eq!(
            verify(&"a".repeat(MAX_TOKEN_LEN + 1)),
            Err(TokenError::Malformed)
        );
        assert_eq!(token_kid("garbage"), None);

        // Every segment is strict base64url: padding makes the token
        // malformed even when the signature covers it.
        let header_b64 = b64u_encode(r#"{"alg":"EdDSA","kid":"k1"}"#);
        let claims_b64 = b64u_encode(serde_json::to_vec(&claims()).unwrap());
        for (h, c) in [
            (format!("{header_b64}="), claims_b64.clone()),
            (header_b64.clone(), format!("{claims_b64}=")),
        ] {
            let input = format!("{h}.{c}");
            let sig = b64u_encode(key().sign(input.as_bytes()).to_bytes());
            assert_eq!(
                verify(&format!("{input}.{sig}")),
                Err(TokenError::Malformed)
            );
        }
        assert_eq!(verify(&format!("{token}=")), Err(TokenError::Malformed));
        // Claims that are not a JSON object are malformed, not bad claims.
        let array = format!("{header}.{}.{signature}", b64u_encode("[1]"));
        assert_eq!(verify(&array), Err(TokenError::Malformed));

        // A correctly signed token whose claims are incomplete.
        let partial = sign_compact(
            &json!({"alg":"EdDSA","kid":"k1"}),
            br#"{"iss":"https://spacering.net"}"#,
            &key(),
        );
        assert_eq!(verify(&partial), Err(TokenError::BadClaims));
    }

    #[test]
    fn jwks_parsing() {
        let jwks: Jwks = serde_json::from_value(json!({"keys":[
            {"kty":"RSA","n":"x","e":"AQAB","kid":"r"},
            {"kty":"OKP","crv":"Ed25519","x": b64u_encode(key().verifying_key().as_bytes()),"kid":"k1","alg":"EdDSA","use":"sig"}
        ]}))
        .unwrap();
        assert!(jwks.find("k1").is_some());
        assert!(jwks.find("r").is_none());
        assert!(jwks.find("nope").is_none());
        let encoded = serde_json::to_value(Jwk::ed25519("k1", &key().verifying_key())).unwrap();
        assert_eq!(encoded["use"], "sig");
        assert_eq!(encoded["kty"], "OKP");
    }

    fn ticket() -> PairTicketClaims {
        PairTicketClaims {
            iss: ISSUER.into(),
            aud: Audience::One("codeg-relay-pair".into()),
            sub: "1234".into(),
            hid: "fvyrmqvxe2yeialcpsu7xlbs6u".into(),
            dpk: b64u_encode(crate::noise::x25519_public_key(&[7u8; 32]).unwrap()),
            iat: NOW - 10,
            exp: NOW + 290,
            jti: "Zm9vYmFy_-1".into(),
        }
    }

    fn verify_ticket(claims: &PairTicketClaims) -> Result<PairTicketClaims, TokenError> {
        verify_pair_ticket(&sign_pair_ticket(claims, "k1", &key()), &jwks(), ISSUER, NOW)
    }

    #[test]
    fn valid_pair_ticket() {
        let claims = ticket();
        assert_eq!(verify_ticket(&claims), Ok(claims.clone()));
        assert_eq!(
            claims.device_key(),
            crate::noise::x25519_public_key(&[7u8; 32]).unwrap()
        );
    }

    #[test]
    fn tickets_and_relay_tokens_never_pass_for_each_other() {
        // A relay token lacks `dpk`; a ticket lacks `tier` and `lim`; and
        // each carries the other's audience only if forged.
        let relay = sign_relay_token(&claims(), "k1", &key());
        assert_eq!(
            verify_pair_ticket(&relay, &jwks(), ISSUER, NOW),
            Err(TokenError::BadClaims)
        );
        let signed = sign_pair_ticket(&ticket(), "k1", &key());
        assert_eq!(verify(&signed), Err(TokenError::BadClaims));
        let mut wrong_aud = ticket();
        wrong_aud.aud = Audience::One("codeg-relay".into());
        assert_eq!(verify_ticket(&wrong_aud), Err(TokenError::BadAudience));
        let mut many = ticket();
        many.aud = Audience::Many(vec!["codeg-relay-pair".into()]);
        assert_eq!(verify_ticket(&many), Err(TokenError::BadClaims));
    }

    #[test]
    fn pair_ticket_claims() {
        let mut long = ticket();
        long.exp = long.iat + 301;
        assert_eq!(verify_ticket(&long), Err(TokenError::LifetimeTooLong));
        let mut five_minutes = ticket();
        five_minutes.exp = five_minutes.iat + 300;
        assert!(verify_ticket(&five_minutes).is_ok());

        let mut expired = ticket();
        expired.iat = NOW - 400;
        expired.exp = NOW - 120;
        assert_eq!(verify_ticket(&expired), Err(TokenError::Expired));

        for dpk in [
            String::new(),
            b64u_encode([1u8; 31]),
            // Small order: every DH with it is all zeros.
            b64u_encode([0u8; 32]),
            {
                let mut one = [0u8; 32];
                one[0] = 1;
                b64u_encode(one)
            },
        ] {
            let mut bad = ticket();
            bad.dpk = dpk;
            assert_eq!(verify_ticket(&bad), Err(TokenError::BadClaims));
        }

        for jti in ["", "has space", "a+b", &"j".repeat(65)] {
            let mut bad = ticket();
            bad.jti = jti.into();
            assert_eq!(verify_ticket(&bad), Err(TokenError::BadClaims), "{jti}");
        }
        let mut longest = ticket();
        longest.jti = "j".repeat(64);
        assert!(verify_ticket(&longest).is_ok());

        let mut sub = ticket();
        sub.sub = "01234".into();
        assert_eq!(verify_ticket(&sub), Err(TokenError::BadClaims));
        let mut hid = ticket();
        hid.hid = "not-a-host".into();
        assert_eq!(verify_ticket(&hid), Err(TokenError::BadClaims));
        let mut iss = ticket();
        iss.iss = "https://evil.example".into();
        assert_eq!(verify_ticket(&iss), Err(TokenError::BadIssuer));
    }

    #[test]
    fn pair_tickets_need_a_known_key_and_a_good_signature() {
        let token = sign_pair_ticket(&ticket(), "k2", &key());
        assert_eq!(
            verify_pair_ticket(&token, &jwks(), ISSUER, NOW),
            Err(TokenError::UnknownKid)
        );
        let other = SigningKey::from_bytes(&[12u8; 32]);
        let token = sign_pair_ticket(&ticket(), "k1", &other);
        assert_eq!(
            verify_pair_ticket(&token, &jwks(), ISSUER, NOW),
            Err(TokenError::BadSignature)
        );
    }
}
