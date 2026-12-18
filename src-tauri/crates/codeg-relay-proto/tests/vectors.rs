//! Recomputes every shared vector in `relay-shell/test-vectors/vectors.json`
//! (generated from the TypeScript implementation by
//! `relay-shell/scripts/gen-vectors.ts`) with this crate, so the two
//! implementations cannot drift apart. A missing file is a failure.

use codeg_relay_proto::{
    b64u_decode, b64u_decode_array, b64u_encode, decode_frame, encode_frame, hkdf_sha256,
    host_id_from_pk, is_valid_host_id, normalize_origin, prologue, sas_code, verify_noise_binding,
    verify_pop, verify_register, verify_relay_token, x25519_public_key, Flags, Frame, HostIdentity,
    Jwks, Msg2, NoiseError, NoiseInitiator, NoiseResponder, NoiseTransport, Op, PairingLink,
    RelayClaims,
};
use serde::Deserialize;
use serde_json::Value;

const VECTORS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../relay-shell/test-vectors/vectors.json"
);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Vectors {
    version: u32,
    host_id: Vec<HostIdVector>,
    hkdf: Vec<HkdfVector>,
    sas: Vec<SasVector>,
    origin: Vec<OriginVector>,
    /// Inputs every implementation must reject (on top of `origin` entries
    /// whose `normalized` is null).
    #[serde(default)]
    origin_invalid: Vec<String>,
    frame: Vec<FrameVector>,
    /// The sections below are defaulted like `noise_binding`: each test
    /// fails on its own when its section is missing.
    #[serde(default)]
    frame_invalid: Vec<FrameInvalidVector>,
    #[serde(default)]
    b64u: Vec<B64uVector>,
    #[serde(default)]
    b64u_invalid: Vec<String>,
    #[serde(default)]
    host_id_invalid: Vec<String>,
    pop: Vec<PopVector>,
    register: Vec<RegisterVector>,
    /// Defaulted so the other sections still run against a vectors file
    /// generated before this section existed; `noise_binding_vectors` then
    /// fails on its own.
    #[serde(default)]
    noise_binding: Vec<NoiseBindingVector>,
    #[serde(default)]
    noise_binding_invalid: Vec<NoiseBindingInvalidVector>,
    #[serde(default)]
    x25519_low_order: Vec<String>,
    pairing_link: Vec<PairingLinkVector>,
    jws: Vec<JwsVector>,
    noise: Vec<NoiseVector>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostIdVector {
    ed25519_pk: String,
    host_id: String,
}

#[derive(Deserialize)]
struct HkdfVector {
    ikm: String,
    info: String,
    len: usize,
    okm: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SasVector {
    handshake_hash: String,
    sas: String,
}

#[derive(Deserialize)]
struct OriginVector {
    input: String,
    /// `null` when the input must be rejected.
    normalized: Option<String>,
}

#[derive(Deserialize)]
struct FrameVector {
    op: u8,
    flags: u8,
    stream: u32,
    payload: String,
    encoded: String,
}

#[derive(Deserialize)]
struct FrameInvalidVector {
    name: String,
    plaintext: String,
}

#[derive(Deserialize)]
struct B64uVector {
    text: String,
    hex: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PopVector {
    ed25519_seed: String,
    origin: String,
    nonce: String,
    sig: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterVector {
    ed25519_seed: String,
    /// Decimal string (a number is accepted too).
    srn: Value,
    host_id: String,
    ts: i64,
    sig: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NoiseBindingVector {
    ed25519_seed: String,
    host_noise_pk: String,
    sig: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NoiseBindingInvalidVector {
    name: String,
    host_id: String,
    host_pk: String,
    host_noise_pk: String,
    sig: String,
}

#[derive(Deserialize)]
struct PairingLinkVector {
    link: String,
    payload: PairingLink,
}

#[derive(Deserialize)]
struct JwsVector {
    jwks: Jwks,
    token: String,
    now: i64,
    issuer: String,
    valid: bool,
    claims: Option<RelayClaims>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NoiseVector {
    pattern: String,
    prologue: String,
    psk: Option<String>,
    init_static_priv: String,
    init_ephemeral_priv: String,
    resp_static_priv: String,
    resp_ephemeral_priv: String,
    msg1_payload: String,
    msg2_payload: String,
    msg1: String,
    msg2: String,
    handshake_hash: String,
    transport: Vec<TransportVector>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TransportVector {
    dir: String,
    rekey_before: bool,
    plaintext: String,
    ciphertext: String,
}

fn load() -> Vectors {
    let text = std::fs::read_to_string(VECTORS).unwrap_or_else(|err| {
        panic!("{VECTORS}: {err} (generate it with relay-shell/scripts/gen-vectors.ts)")
    });
    let vectors: Vectors =
        serde_json::from_str(&text).unwrap_or_else(|err| panic!("{VECTORS}: {err}"));
    assert_eq!(vectors.version, 1, "unsupported vectors version");
    vectors
}

fn unhex(text: &str) -> Vec<u8> {
    hex::decode(text).unwrap_or_else(|err| panic!("bad hex {text:?}: {err}"))
}

fn unhex32(text: &str) -> [u8; 32] {
    <[u8; 32]>::try_from(unhex(text).as_slice())
        .unwrap_or_else(|_| panic!("expected 32 bytes of hex: {text:?}"))
}

#[test]
fn host_id_vectors() {
    let all = load();
    assert!(!all.host_id.is_empty());
    for v in all.host_id {
        assert_eq!(host_id_from_pk(&unhex32(&v.ed25519_pk)), v.host_id);
        assert!(is_valid_host_id(&v.host_id), "{}", v.host_id);
    }
    assert!(
        !all.host_id_invalid.is_empty(),
        "hostIdInvalid section missing"
    );
    for text in &all.host_id_invalid {
        assert!(!is_valid_host_id(text), "{text:?} should be rejected");
    }
}

#[test]
fn b64u_vectors() {
    let all = load();
    assert!(!all.b64u.is_empty(), "b64u section missing");
    for v in &all.b64u {
        assert_eq!(
            b64u_decode(&v.text).map(hex::encode).as_deref(),
            Ok(v.hex.as_str()),
            "{:?}",
            v.text
        );
        assert_eq!(b64u_encode(unhex(&v.hex)), v.text);
    }
    assert!(!all.b64u_invalid.is_empty(), "b64uInvalid section missing");
    for text in &all.b64u_invalid {
        assert!(b64u_decode(text).is_err(), "{text:?} should be rejected");
    }
}

#[test]
fn hkdf_vectors() {
    let vectors = load().hkdf;
    assert!(!vectors.is_empty());
    for v in vectors {
        let okm = hkdf_sha256(&unhex(&v.ikm), &v.info, v.len).expect("HKDF length");
        assert_eq!(hex::encode(okm), v.okm, "info {:?}", v.info);
    }
}

#[test]
fn sas_vectors() {
    let vectors = load().sas;
    assert!(!vectors.is_empty());
    for v in vectors {
        assert_eq!(sas_code(&unhex(&v.handshake_hash)), v.sas);
    }
}

#[test]
fn origin_vectors() {
    let all = load();
    for input in &all.origin_invalid {
        assert!(
            normalize_origin(input).is_err(),
            "{input} should be rejected"
        );
    }
    let vectors = all.origin;
    assert!(!vectors.is_empty());
    for v in vectors {
        let result = normalize_origin(&v.input);
        match v.normalized {
            Some(expected) => assert_eq!(result.as_deref(), Ok(expected.as_str()), "{}", v.input),
            None => assert!(result.is_err(), "{} should be rejected", v.input),
        }
    }
}

#[test]
fn frame_vectors() {
    let vectors = load().frame;
    assert!(!vectors.is_empty());
    for v in vectors {
        let op = Op::from_u8(v.op).unwrap_or_else(|| panic!("unknown op {}", v.op));
        let flags = Flags::from_bits(v.flags).unwrap_or_else(|| panic!("bad flags {}", v.flags));
        let frame = Frame::new(op, flags, v.stream, unhex(&v.payload));
        assert_eq!(hex::encode(encode_frame(&frame).unwrap()), v.encoded);
        assert_eq!(decode_frame(&unhex(&v.encoded)).unwrap(), frame);
    }
}

#[test]
fn frame_invalid_vectors() {
    let vectors = load().frame_invalid;
    assert!(!vectors.is_empty(), "frameInvalid section missing");
    for v in vectors {
        assert!(
            decode_frame(&unhex(&v.plaintext)).is_err(),
            "{} should be rejected",
            v.name
        );
    }
}

#[test]
fn pop_vectors() {
    let vectors = load().pop;
    assert!(!vectors.is_empty());
    for v in vectors {
        let identity = HostIdentity::from_parts(unhex32(&v.ed25519_seed), [0u8; 32]).unwrap();
        let nonce = unhex(&v.nonce);
        let sig = identity.sign_pop(&v.origin, &nonce);
        assert_eq!(hex::encode(sig), v.sig);
        assert!(verify_pop(&identity.ed25519_pk(), &v.origin, &nonce, &sig));
    }
}

#[test]
fn register_vectors() {
    let vectors = load().register;
    assert!(!vectors.is_empty());
    for v in vectors {
        let srn = match &v.srn {
            Value::String(text) => text.parse::<u64>().expect("srn"),
            other => other.as_u64().expect("srn"),
        };
        let identity = HostIdentity::from_parts(unhex32(&v.ed25519_seed), [0u8; 32]).unwrap();
        assert_eq!(identity.host_id(), v.host_id);
        let sig = identity.sign_register(srn, v.ts);
        assert_eq!(hex::encode(sig), v.sig);
        assert!(verify_register(
            &identity.ed25519_pk(),
            srn,
            &v.host_id,
            v.ts,
            &sig
        ));
    }
}

#[test]
fn noise_binding_vectors() {
    let vectors = load().noise_binding;
    assert!(!vectors.is_empty(), "noiseBinding section missing");
    for v in vectors {
        let identity = HostIdentity::from_parts(unhex32(&v.ed25519_seed), [0u8; 32]).unwrap();
        let noise_pk = unhex32(&v.host_noise_pk);
        let sig = identity.sign_noise_binding(&noise_pk);
        assert_eq!(hex::encode(sig), v.sig);
        assert!(verify_noise_binding(
            &identity.ed25519_pk(),
            &noise_pk,
            &sig
        ));
    }
}

#[test]
fn noise_binding_invalid_vectors() {
    let vectors = load().noise_binding_invalid;
    assert!(!vectors.is_empty(), "noiseBindingInvalid section missing");
    for v in vectors {
        let host_pk = unhex32(&v.host_pk);
        let noise_pk = unhex32(&v.host_noise_pk);
        // A signature of the wrong length never decodes as `noiseSig`.
        let accepted = <[u8; 64]>::try_from(unhex(&v.sig).as_slice()).is_ok_and(|sig| {
            verify_noise_binding(&host_pk, &noise_pk, &sig)
                && host_id_from_pk(&host_pk) == v.host_id
        });
        assert!(!accepted, "{} should be rejected", v.name);
    }
}

#[test]
fn x25519_low_order_vectors() {
    let all = load();
    assert!(
        !all.x25519_low_order.is_empty(),
        "x25519LowOrder section missing"
    );
    let v = all.noise.first().expect("a noise vector");
    let init_static = unhex32(&v.init_static_priv);
    let psk = v.psk.as_deref().map(unhex32);
    for point in &all.x25519_low_order {
        let bad = unhex32(point);
        // Given to a Device as the Host's key.
        assert!(
            matches!(
                NoiseInitiator::resume(&init_static, &bad, &prologue("h", "c")),
                Err(NoiseError::LowOrderKey)
            ),
            "{point}"
        );
        // As the Device's ephemeral key, which leads msg1 in the clear.
        let mut resp = NoiseResponder::with_fixed_ephemeral_for_testing_only(
            &unhex32(&v.resp_static_priv),
            psk.as_ref(),
            &unhex(&v.prologue),
            &unhex32(&v.resp_ephemeral_priv),
        )
        .unwrap();
        let mut msg1 = unhex(&v.msg1);
        msg1[..32].copy_from_slice(&bad);
        assert!(
            matches!(resp.read_msg1(&msg1), Err(NoiseError::LowOrderKey)),
            "{point}"
        );
    }
}

#[test]
fn pairing_link_vectors() {
    let vectors = load().pairing_link;
    assert!(!vectors.is_empty());
    for v in vectors {
        assert_eq!(PairingLink::decode(&v.link).unwrap(), v.payload);
        let (origin, _) = v.link.split_once("/#pair=").expect("pairing link shape");
        assert_eq!(v.payload.encode(origin), v.link);
    }
}

#[test]
fn jws_vectors() {
    let vectors = load().jws;
    assert!(!vectors.is_empty());
    for v in vectors {
        let result = verify_relay_token(&v.token, &v.jwks, &v.issuer, v.now);
        if v.valid {
            let claims = result.unwrap_or_else(|err| panic!("{}: {err}", v.token));
            if let Some(expected) = v.claims {
                assert_eq!(claims, expected);
            }
        } else {
            let err = match result {
                Ok(_) => panic!("{} should be rejected", v.token),
                Err(err) => err,
            };
            if let Some(expected) = v.error {
                // The TypeScript verifier that generated the vectors groups
                // some failures under one name.
                let accepted: &[&str] = match expected.as_str() {
                    "bad_header" => &["bad_alg", "missing_kid", "crit", "bad_typ"],
                    "lifetime" => &["lifetime_too_long", "bad_claims"],
                    "expired" => &["token_expired"],
                    _ => &[],
                };
                assert!(
                    accepted.contains(&err.code())
                        || accepted.contains(&err.wire_code())
                        || err.code() == expected
                        || err.wire_code() == expected,
                    "expected {expected}, got {} ({})",
                    err.code(),
                    v.token
                );
            }
        }
    }
}

#[test]
fn noise_vectors() {
    let vectors = load().noise;
    assert!(!vectors.is_empty());
    for v in vectors {
        let psk = v.psk.as_deref().map(unhex32);
        match (v.pattern.as_str(), psk.is_some()) {
            ("IKpsk1", true) | ("IK", false) => {}
            (pattern, has_psk) => panic!("pattern {pattern} with psk: {has_psk}"),
        }
        let prologue = unhex(&v.prologue);
        let init_static = unhex32(&v.init_static_priv);
        let resp_static = unhex32(&v.resp_static_priv);
        let host_pk = x25519_public_key(&resp_static).unwrap();

        let mut init = NoiseInitiator::with_fixed_ephemeral_for_testing_only(
            &init_static,
            &host_pk,
            psk.as_ref(),
            &prologue,
            &unhex32(&v.init_ephemeral_priv),
        )
        .unwrap();
        let mut resp = NoiseResponder::with_fixed_ephemeral_for_testing_only(
            &resp_static,
            psk.as_ref(),
            &prologue,
            &unhex32(&v.resp_ephemeral_priv),
        )
        .unwrap();

        let msg1 = init.write_msg1(&unhex(&v.msg1_payload)).unwrap();
        assert_eq!(hex::encode(&msg1), v.msg1);
        let (payload, device_pk) = resp.read_msg1(&msg1).unwrap();
        assert_eq!(hex::encode(payload), v.msg1_payload);
        assert_eq!(device_pk, x25519_public_key(&init_static).unwrap());

        let msg2 = resp.write_msg2(&unhex(&v.msg2_payload)).unwrap();
        assert_eq!(hex::encode(&msg2), v.msg2);
        assert_eq!(hex::encode(init.read_msg2(&msg2).unwrap()), v.msg2_payload);
        // A whole msg2: the identity the prologue names signs the Noise key
        // the handshake ran with.
        let body: Msg2 = serde_json::from_slice(&unhex(&v.msg2_payload)).unwrap();
        let identity_pk = b64u_decode_array::<32>(&body.host_pk).unwrap();
        let noise_sig = b64u_decode_array::<64>(&body.noise_sig).unwrap();
        assert!(verify_noise_binding(&identity_pk, &host_pk, &noise_sig));
        let host_id = host_id_from_pk(&identity_pk);
        assert!(prologue
            .windows(host_id.len())
            .any(|window| window == host_id.as_bytes()));
        assert_eq!(
            hex::encode(resp.handshake_hash().unwrap()),
            v.handshake_hash
        );
        assert_eq!(init.handshake_hash(), resp.handshake_hash());

        let mut device = init.into_transport().unwrap();
        let mut host = resp.into_transport().unwrap();
        for t in &v.transport {
            let (sender, receiver): (&mut NoiseTransport, &mut NoiseTransport) =
                match t.dir.as_str() {
                    "i2r" => (&mut device, &mut host),
                    "r2i" => (&mut host, &mut device),
                    other => panic!("unknown direction {other}"),
                };
            if t.rekey_before {
                sender.rekey_outgoing();
                receiver.rekey_incoming();
            }
            let plaintext = unhex(&t.plaintext);
            let ciphertext = sender.encrypt(&plaintext).unwrap();
            assert_eq!(hex::encode(&ciphertext), t.ciphertext);
            assert_eq!(receiver.decrypt(&ciphertext).unwrap(), plaintext);
        }
    }
}
