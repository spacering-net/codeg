//! Noise sessions over `snow`.
//!
//! The Device is the initiator, the Host the responder. Pairing uses
//! `Noise_IKpsk1_25519_AESGCM_SHA256` with the PSK derived from the pairing
//! secret; resume uses `Noise_IK_25519_AESGCM_SHA256`. Both are two-message
//! handshakes, so the handshake hash for the SAS is final once msg2 has been
//! written (Host) or read (Device).
//!
//! `snow`'s X25519 accepts public keys of small order, whose shared secret is
//! all zeros whatever the private key; every key a peer chooses (its
//! ephemeral and static keys, and the Host key a Device is given) is checked
//! here before the handshake goes on, as WebCrypto does on the Shell side.

use snow::params::{DHChoice, NoiseParams};
use snow::resolvers::{CryptoResolver, DefaultResolver};
use snow::types::Dh;
use snow::{Builder, HandshakeState, TransportState};

use crate::consts::{
    MAX_FRAME_PLAINTEXT, MAX_NOISE_MESSAGE, NOISE_PATTERN_PAIR, NOISE_PATTERN_RESUME,
    NOISE_TAG_LEN, POP_CONTEXT, PSK_LOCATION,
};
use crate::frame::{decode_frame, encode_frame, Frame, FrameError};

#[derive(Debug, thiserror::Error)]
pub enum NoiseError {
    #[error("noise: {0}")]
    Snow(#[from] snow::Error),
    #[error("noise message of {0} bytes is outside the allowed size")]
    MessageSize(usize),
    #[error("plaintext of {0} bytes exceeds one Noise transport message")]
    PlaintextTooLarge(usize),
    #[error("noise handshake is not finished")]
    HandshakeIncomplete,
    #[error("unexpected key length from the Noise backend")]
    KeyLength,
    #[error("X25519 is unavailable in the Noise backend")]
    Unsupported,
    #[error("X25519 public key of small order")]
    LowOrderKey,
    #[error(transparent)]
    Frame(#[from] FrameError),
}

/// `UTF8("codeg-relay/1\n" + hostId + "\n" + connId)`.
pub fn prologue(host_id: &str, conn_id: &str) -> Vec<u8> {
    format!("{POP_CONTEXT}{host_id}\n{conn_id}").into_bytes()
}

/// X25519 public key of a private key, using the same backend as the
/// handshakes (so a key accepted here is a key `snow` uses identically).
pub fn x25519_public_key(private_key: &[u8; 32]) -> Result<[u8; 32], NoiseError> {
    let mut dh = DefaultResolver
        .resolve_dh(&DHChoice::Curve25519)
        .ok_or(NoiseError::Unsupported)?;
    Dh::set(&mut *dh, private_key);
    <[u8; 32]>::try_from(Dh::pubkey(&*dh)).map_err(|_| NoiseError::KeyLength)
}

/// Private key used to probe a public key's order. Any key does: X25519
/// clamps it to a multiple of the cofactor, so the result is all zeros
/// exactly when the point has small order (RFC 7748 §6.1).
const LOW_ORDER_PROBE: [u8; 32] = [0x5a; 32];

/// Whether an X25519 public key has small order, i.e. a DH with it yields
/// all zeros.
fn is_low_order(public: &[u8; 32]) -> Result<bool, NoiseError> {
    let mut dh = DefaultResolver
        .resolve_dh(&DHChoice::Curve25519)
        .ok_or(NoiseError::Unsupported)?;
    Dh::set(&mut *dh, &LOW_ORDER_PROBE);
    let mut shared = [0u8; 32];
    Dh::dh(&*dh, public, &mut shared)?;
    Ok(shared.iter().all(|byte| *byte == 0))
}

/// Whether an X25519 public key must be refused because it has small order
/// (a key that cannot be checked counts as one).
pub fn is_small_order_x25519(public: &[u8; 32]) -> bool {
    is_low_order(public).unwrap_or(true)
}

fn reject_low_order(public: &[u8; 32]) -> Result<(), NoiseError> {
    if is_low_order(public)? {
        Err(NoiseError::LowOrderKey)
    } else {
        Ok(())
    }
}

/// Rejects the peer's ephemeral key, which leads its handshake message in
/// the clear. A message too short to hold one is left to `snow` to refuse.
fn reject_low_order_ephemeral(message: &[u8]) -> Result<(), NoiseError> {
    match message.get(..32).and_then(|key| <&[u8; 32]>::try_from(key).ok()) {
        Some(ephemeral) => reject_low_order(ephemeral),
        None => Ok(()),
    }
}

/// A fresh X25519 private key (the Device side's static key in tests and
/// tools; the Host keeps its key in [`crate::HostIdentity`]).
pub fn generate_x25519_private_key() -> [u8; 32] {
    use rand::RngCore;
    let mut key = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut key);
    key
}

fn build(
    initiator: bool,
    psk: Option<&[u8; 32]>,
    local_static: &[u8; 32],
    remote_static: Option<&[u8; 32]>,
    prologue: &[u8],
    fixed_ephemeral: Option<&[u8; 32]>,
) -> Result<HandshakeState, NoiseError> {
    let pattern = if psk.is_some() {
        NOISE_PATTERN_PAIR
    } else {
        NOISE_PATTERN_RESUME
    };
    let params: NoiseParams = pattern.parse()?;
    let mut builder = Builder::new(params)
        .local_private_key(local_static)?
        .prologue(prologue)?;
    if let Some(psk) = psk {
        builder = builder.psk(PSK_LOCATION, psk)?;
    }
    if let Some(remote) = remote_static {
        reject_low_order(remote)?;
        builder = builder.remote_public_key(remote)?;
    }
    if let Some(ephemeral) = fixed_ephemeral {
        builder = builder.fixed_ephemeral_key_for_testing_only(ephemeral);
    }
    Ok(if initiator {
        builder.build_initiator()?
    } else {
        builder.build_responder()?
    })
}

fn check_message_size(message: &[u8]) -> Result<(), NoiseError> {
    if message.len() > MAX_NOISE_MESSAGE {
        Err(NoiseError::MessageSize(message.len()))
    } else {
        Ok(())
    }
}

fn write_handshake(hs: &mut HandshakeState, payload: &[u8]) -> Result<Vec<u8>, NoiseError> {
    let mut buf = vec![0u8; MAX_NOISE_MESSAGE];
    let len = hs.write_message(payload, &mut buf)?;
    buf.truncate(len);
    Ok(buf)
}

fn read_handshake(hs: &mut HandshakeState, message: &[u8]) -> Result<Vec<u8>, NoiseError> {
    check_message_size(message)?;
    let mut payload = vec![0u8; message.len()];
    let len = hs.read_message(message, &mut payload)?;
    payload.truncate(len);
    Ok(payload)
}

fn handshake_hash_of(hs: &HandshakeState) -> Result<[u8; 32], NoiseError> {
    <[u8; 32]>::try_from(hs.get_handshake_hash()).map_err(|_| NoiseError::KeyLength)
}

fn remote_static_of(remote: Option<&[u8]>) -> Result<[u8; 32], NoiseError> {
    let remote = remote.ok_or(NoiseError::HandshakeIncomplete)?;
    <[u8; 32]>::try_from(remote).map_err(|_| NoiseError::KeyLength)
}

/// Host side of a tunnel handshake.
pub struct NoiseResponder {
    hs: HandshakeState,
    handshake_hash: Option<[u8; 32]>,
}

impl std::fmt::Debug for NoiseResponder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NoiseResponder")
            .field("finished", &self.handshake_hash.is_some())
            .finish_non_exhaustive()
    }
}

impl NoiseResponder {
    /// Pairing (`IKpsk1`) with the PSK of the pairing secret.
    pub fn pairing(
        static_private: &[u8; 32],
        psk: &[u8; 32],
        prologue: &[u8],
    ) -> Result<Self, NoiseError> {
        Self::from_state(build(
            false,
            Some(psk),
            static_private,
            None,
            prologue,
            None,
        )?)
    }

    /// Resume (`IK`).
    pub fn resume(static_private: &[u8; 32], prologue: &[u8]) -> Result<Self, NoiseError> {
        Self::from_state(build(false, None, static_private, None, prologue, None)?)
    }

    /// Deterministic handshakes for test vectors. Never use outside tests: a
    /// fixed ephemeral key breaks forward secrecy.
    #[doc(hidden)]
    pub fn with_fixed_ephemeral_for_testing_only(
        static_private: &[u8; 32],
        psk: Option<&[u8; 32]>,
        prologue: &[u8],
        ephemeral_private: &[u8; 32],
    ) -> Result<Self, NoiseError> {
        Self::from_state(build(
            false,
            psk,
            static_private,
            None,
            prologue,
            Some(ephemeral_private),
        )?)
    }

    fn from_state(hs: HandshakeState) -> Result<Self, NoiseError> {
        Ok(NoiseResponder {
            hs,
            handshake_hash: None,
        })
    }

    /// Reads the Device's first message. Returns its payload and the
    /// Device's static public key. With a wrong PSK this fails (`Decrypt`);
    /// a Device key of small order fails with [`NoiseError::LowOrderKey`].
    pub fn read_msg1(&mut self, message: &[u8]) -> Result<(Vec<u8>, [u8; 32]), NoiseError> {
        reject_low_order_ephemeral(message)?;
        let payload = read_handshake(&mut self.hs, message)?;
        let remote = remote_static_of(self.hs.get_remote_static())?;
        reject_low_order(&remote)?;
        Ok((payload, remote))
    }

    /// Writes msg2, which completes the handshake.
    pub fn write_msg2(&mut self, payload: &[u8]) -> Result<Vec<u8>, NoiseError> {
        let message = write_handshake(&mut self.hs, payload)?;
        self.handshake_hash = Some(handshake_hash_of(&self.hs)?);
        Ok(message)
    }

    /// The final handshake hash (input of [`crate::sas_code`]); `None` until
    /// msg2 has been written.
    pub fn handshake_hash(&self) -> Option<[u8; 32]> {
        self.handshake_hash
    }

    pub fn into_transport(self) -> Result<NoiseTransport, NoiseError> {
        if self.handshake_hash.is_none() {
            return Err(NoiseError::HandshakeIncomplete);
        }
        Ok(NoiseTransport {
            state: self.hs.into_transport_mode()?,
        })
    }
}

/// Device side of a tunnel handshake (the Shell implements it in
/// TypeScript; this one serves Rust tests and test clients).
pub struct NoiseInitiator {
    hs: HandshakeState,
    handshake_hash: Option<[u8; 32]>,
}

impl std::fmt::Debug for NoiseInitiator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NoiseInitiator")
            .field("finished", &self.handshake_hash.is_some())
            .finish_non_exhaustive()
    }
}

impl NoiseInitiator {
    /// Pairing (`IKpsk1`) towards the Host's `hostNoisePk`.
    pub fn pairing(
        static_private: &[u8; 32],
        host_noise_pk: &[u8; 32],
        psk: &[u8; 32],
        prologue: &[u8],
    ) -> Result<Self, NoiseError> {
        Self::from_state(build(
            true,
            Some(psk),
            static_private,
            Some(host_noise_pk),
            prologue,
            None,
        )?)
    }

    /// Resume (`IK`) towards the stored `hostNoisePk`.
    pub fn resume(
        static_private: &[u8; 32],
        host_noise_pk: &[u8; 32],
        prologue: &[u8],
    ) -> Result<Self, NoiseError> {
        Self::from_state(build(
            true,
            None,
            static_private,
            Some(host_noise_pk),
            prologue,
            None,
        )?)
    }

    /// Deterministic handshakes for test vectors. Never use outside tests.
    #[doc(hidden)]
    pub fn with_fixed_ephemeral_for_testing_only(
        static_private: &[u8; 32],
        host_noise_pk: &[u8; 32],
        psk: Option<&[u8; 32]>,
        prologue: &[u8],
        ephemeral_private: &[u8; 32],
    ) -> Result<Self, NoiseError> {
        Self::from_state(build(
            true,
            psk,
            static_private,
            Some(host_noise_pk),
            prologue,
            Some(ephemeral_private),
        )?)
    }

    fn from_state(hs: HandshakeState) -> Result<Self, NoiseError> {
        Ok(NoiseInitiator {
            hs,
            handshake_hash: None,
        })
    }

    pub fn write_msg1(&mut self, payload: &[u8]) -> Result<Vec<u8>, NoiseError> {
        write_handshake(&mut self.hs, payload)
    }

    /// Reads msg2, which completes the handshake; returns its payload.
    pub fn read_msg2(&mut self, message: &[u8]) -> Result<Vec<u8>, NoiseError> {
        reject_low_order_ephemeral(message)?;
        let payload = read_handshake(&mut self.hs, message)?;
        self.handshake_hash = Some(handshake_hash_of(&self.hs)?);
        Ok(payload)
    }

    /// The final handshake hash; `None` until msg2 has been read.
    pub fn handshake_hash(&self) -> Option<[u8; 32]> {
        self.handshake_hash
    }

    pub fn into_transport(self) -> Result<NoiseTransport, NoiseError> {
        if self.handshake_hash.is_none() {
            return Err(NoiseError::HandshakeIncomplete);
        }
        Ok(NoiseTransport {
            state: self.hs.into_transport_mode()?,
        })
    }
}

/// An established tunnel. Each message is one binary WebSocket frame of at
/// most [`MAX_NOISE_MESSAGE`] bytes.
pub struct NoiseTransport {
    state: TransportState,
}

impl std::fmt::Debug for NoiseTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NoiseTransport").finish_non_exhaustive()
    }
}

impl NoiseTransport {
    /// Encrypts one transport message (plaintext ≤ [`MAX_FRAME_PLAINTEXT`]).
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if plaintext.len() > MAX_FRAME_PLAINTEXT {
            return Err(NoiseError::PlaintextTooLarge(plaintext.len()));
        }
        let mut out = vec![0u8; plaintext.len() + NOISE_TAG_LEN];
        let len = self.state.write_message(plaintext, &mut out)?;
        out.truncate(len);
        Ok(out)
    }

    /// Decrypts one transport message. Any failure must close the tunnel:
    /// the receive nonce does not advance on failure, so the session cannot
    /// continue in step with the peer.
    pub fn decrypt(&mut self, message: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if message.len() < NOISE_TAG_LEN || message.len() > MAX_NOISE_MESSAGE {
            return Err(NoiseError::MessageSize(message.len()));
        }
        let mut out = vec![0u8; message.len() - NOISE_TAG_LEN];
        let len = self.state.read_message(message, &mut out)?;
        out.truncate(len);
        Ok(out)
    }

    /// Pads, encodes and encrypts one tunnel frame.
    pub fn encrypt_frame(&mut self, frame: &Frame) -> Result<Vec<u8>, NoiseError> {
        let plaintext = encode_frame(frame)?;
        self.encrypt(&plaintext)
    }

    /// Decrypts and decodes one tunnel frame.
    pub fn decrypt_frame(&mut self, message: &[u8]) -> Result<Frame, NoiseError> {
        let plaintext = self.decrypt(message)?;
        Ok(decode_frame(&plaintext)?)
    }

    /// Noise `Rekey()` of the sending cipher (after sending `REKEY`).
    pub fn rekey_outgoing(&mut self) {
        self.state.rekey_outgoing();
    }

    /// Noise `Rekey()` of the receiving cipher (after receiving `REKEY`).
    pub fn rekey_incoming(&mut self) {
        self.state.rekey_incoming();
    }

    /// The peer's static public key (the Device's, on the Host).
    pub fn remote_static(&self) -> Option<[u8; 32]> {
        self.state
            .get_remote_static()
            .and_then(|key| <[u8; 32]>::try_from(key).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{Flags, Op};
    use crate::pairing::{sas_code, PairingSecret};

    struct Keys {
        host: [u8; 32],
        host_pk: [u8; 32],
        device: [u8; 32],
        device_pk: [u8; 32],
    }

    fn keys() -> Keys {
        let host = generate_x25519_private_key();
        let device = generate_x25519_private_key();
        Keys {
            host,
            host_pk: x25519_public_key(&host).unwrap(),
            device,
            device_pk: x25519_public_key(&device).unwrap(),
        }
    }

    fn handshake(
        mut initiator: NoiseInitiator,
        mut responder: NoiseResponder,
        expected_device_pk: &[u8; 32],
    ) -> (NoiseTransport, NoiseTransport) {
        let msg1 = initiator.write_msg1(b"{\"proto\":[1]}").unwrap();
        let (payload, remote) = responder.read_msg1(&msg1).unwrap();
        assert_eq!(payload, b"{\"proto\":[1]}");
        assert_eq!(&remote, expected_device_pk);
        assert!(responder.handshake_hash().is_none());
        let msg2 = responder.write_msg2(b"{\"proto\":1}").unwrap();
        let host_hash = responder.handshake_hash().unwrap();
        assert!(initiator.handshake_hash().is_none());
        assert_eq!(initiator.read_msg2(&msg2).unwrap(), b"{\"proto\":1}");
        let device_hash = initiator.handshake_hash().unwrap();
        assert_eq!(host_hash, device_hash);
        assert_eq!(sas_code(&host_hash), sas_code(&device_hash));
        (
            initiator.into_transport().unwrap(),
            responder.into_transport().unwrap(),
        )
    }

    fn exchange(device: &mut NoiseTransport, host: &mut NoiseTransport) {
        for round in 0u8..3 {
            let up = device.encrypt(&[round; 40]).unwrap();
            assert_eq!(up.len(), 40 + NOISE_TAG_LEN);
            assert_eq!(host.decrypt(&up).unwrap(), [round; 40]);
            let down = host.encrypt(&[round + 100; 7]).unwrap();
            assert_eq!(device.decrypt(&down).unwrap(), [round + 100; 7]);
        }
    }

    #[test]
    fn pairing_handshake_and_transport() {
        let k = keys();
        let secret = PairingSecret::generate();
        let prologue = prologue("hostid", "connid");
        let init =
            NoiseInitiator::pairing(&k.device, &k.host_pk, &secret.psk(), &prologue).unwrap();
        let resp = NoiseResponder::pairing(&k.host, &secret.psk(), &prologue).unwrap();
        let (mut device, mut host) = handshake(init, resp, &k.device_pk);
        assert_eq!(host.remote_static(), Some(k.device_pk));
        assert_eq!(device.remote_static(), Some(k.host_pk));
        exchange(&mut device, &mut host);
    }

    #[test]
    fn resume_handshake_and_transport() {
        let k = keys();
        let prologue = prologue("hostid", "connid");
        let init = NoiseInitiator::resume(&k.device, &k.host_pk, &prologue).unwrap();
        let resp = NoiseResponder::resume(&k.host, &prologue).unwrap();
        let (mut device, mut host) = handshake(init, resp, &k.device_pk);
        exchange(&mut device, &mut host);
    }

    #[test]
    fn wrong_psk_fails_on_host() {
        let k = keys();
        let prologue = prologue("hostid", "connid");
        let mut init = NoiseInitiator::pairing(
            &k.device,
            &k.host_pk,
            &PairingSecret::generate().psk(),
            &prologue,
        )
        .unwrap();
        let mut resp =
            NoiseResponder::pairing(&k.host, &PairingSecret::generate().psk(), &prologue).unwrap();
        let msg1 = init.write_msg1(b"{}").unwrap();
        assert!(matches!(
            resp.read_msg1(&msg1),
            Err(NoiseError::Snow(snow::Error::Decrypt))
        ));
    }

    #[test]
    fn wrong_prologue_or_host_key_fails() {
        let k = keys();
        let mut init =
            NoiseInitiator::resume(&k.device, &k.host_pk, &prologue("hostid", "a")).unwrap();
        let mut resp = NoiseResponder::resume(&k.host, &prologue("hostid", "b")).unwrap();
        let msg1 = init.write_msg1(b"{}").unwrap();
        assert!(resp.read_msg1(&msg1).is_err());

        let other = keys();
        let mut init =
            NoiseInitiator::resume(&k.device, &other.host_pk, &prologue("h", "c")).unwrap();
        let mut resp = NoiseResponder::resume(&k.host, &prologue("h", "c")).unwrap();
        let msg1 = init.write_msg1(b"{}").unwrap();
        assert!(resp.read_msg1(&msg1).is_err());
    }

    #[test]
    fn pairing_and_resume_do_not_interoperate() {
        let k = keys();
        let psk = PairingSecret::generate().psk();
        let p = prologue("h", "c");
        let mut init = NoiseInitiator::resume(&k.device, &k.host_pk, &p).unwrap();
        let mut resp = NoiseResponder::pairing(&k.host, &psk, &p).unwrap();
        let msg1 = init.write_msg1(b"{}").unwrap();
        assert!(resp.read_msg1(&msg1).is_err());
    }

    #[test]
    fn transport_requires_finished_handshake() {
        let k = keys();
        let p = prologue("h", "c");
        let mut init = NoiseInitiator::resume(&k.device, &k.host_pk, &p).unwrap();
        let mut resp = NoiseResponder::resume(&k.host, &p).unwrap();
        let msg1 = init.write_msg1(b"").unwrap();
        resp.read_msg1(&msg1).unwrap();
        assert!(matches!(
            resp.into_transport(),
            Err(NoiseError::HandshakeIncomplete)
        ));
        assert!(matches!(
            init.into_transport(),
            Err(NoiseError::HandshakeIncomplete)
        ));
    }

    #[test]
    fn rekey_stays_in_sync() {
        let k = keys();
        let p = prologue("h", "c");
        let init = NoiseInitiator::resume(&k.device, &k.host_pk, &p).unwrap();
        let resp = NoiseResponder::resume(&k.host, &p).unwrap();
        let (mut device, mut host) = handshake(init, resp, &k.device_pk);

        // Device announces REKEY under the old key, then switches.
        let rekey = device.encrypt_frame(&Frame::rekey()).unwrap();
        device.rekey_outgoing();
        let frame = host.decrypt_frame(&rekey).unwrap();
        assert_eq!(frame.op, Op::Rekey);
        host.rekey_incoming();
        exchange(&mut device, &mut host);

        // Host rekeys its own direction independently.
        let rekey = host.encrypt_frame(&Frame::rekey()).unwrap();
        host.rekey_outgoing();
        assert_eq!(device.decrypt_frame(&rekey).unwrap().op, Op::Rekey);
        device.rekey_incoming();
        exchange(&mut device, &mut host);

        // A receiver that misses the switch can no longer decrypt.
        device.rekey_outgoing();
        let message = device.encrypt(b"after").unwrap();
        assert!(host.decrypt(&message).is_err());
    }

    #[test]
    fn transport_size_limits_and_tamper() {
        let k = keys();
        let p = prologue("h", "c");
        let init = NoiseInitiator::resume(&k.device, &k.host_pk, &p).unwrap();
        let resp = NoiseResponder::resume(&k.host, &p).unwrap();
        let (mut device, mut host) = handshake(init, resp, &k.device_pk);

        let max = [1u8; MAX_FRAME_PLAINTEXT];
        let message = device.encrypt(&max).unwrap();
        assert_eq!(message.len(), MAX_NOISE_MESSAGE);
        assert_eq!(host.decrypt(&message).unwrap(), max);
        assert!(matches!(
            device.encrypt(&[0u8; MAX_FRAME_PLAINTEXT + 1]),
            Err(NoiseError::PlaintextTooLarge(_))
        ));
        assert!(matches!(
            host.decrypt(&[0u8; 15]),
            Err(NoiseError::MessageSize(15))
        ));
        assert!(matches!(
            host.decrypt(&[0u8; MAX_NOISE_MESSAGE + 1]),
            Err(NoiseError::MessageSize(_))
        ));

        let frame = Frame::data(1, Flags::FIN, b"hello".to_vec());
        let mut message = device.encrypt_frame(&frame).unwrap();
        assert_eq!(message.len(), 256 + NOISE_TAG_LEN);
        message[3] ^= 0x80;
        assert!(host.decrypt_frame(&message).is_err());
    }

    #[test]
    fn frames_through_the_tunnel() {
        let k = keys();
        let p = prologue("h", "c");
        let init = NoiseInitiator::resume(&k.device, &k.host_pk, &p).unwrap();
        let resp = NoiseResponder::resume(&k.host, &p).unwrap();
        let (mut device, mut host) = handshake(init, resp, &k.device_pk);
        let frame = Frame::data(3, Flags::FIN | Flags::BINARY, vec![7u8; 5000]);
        let message = device.encrypt_frame(&frame).unwrap();
        assert_eq!(message.len(), 16_384 + NOISE_TAG_LEN);
        assert_eq!(host.decrypt_frame(&message).unwrap(), frame);
    }

    /// X25519 points of small order (libsodium's list), and one spelled with
    /// the top bit set, which X25519 ignores.
    const LOW_ORDER: [&str; 8] = [
        "0000000000000000000000000000000000000000000000000000000000000000",
        "0100000000000000000000000000000000000000000000000000000000000000",
        "e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800",
        "5f9c95bca3508c24b1d0b1559c83ef5b04445cc4581c8e86d8224eddd09f1157",
        "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        "eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        "0000000000000000000000000000000000000000000000000000000000000080",
    ];

    fn point(text: &str) -> [u8; 32] {
        <[u8; 32]>::try_from(hex::decode(text).unwrap().as_slice()).unwrap()
    }

    #[test]
    fn low_order_keys_are_refused() {
        let k = keys();
        let p = prologue("h", "c");
        assert!(!is_low_order(&k.host_pk).unwrap());
        assert!(!is_low_order(&k.device_pk).unwrap());
        for text in LOW_ORDER {
            let bad = point(text);
            assert!(is_low_order(&bad).unwrap(), "{text}");

            // Given to a Device as the Host's key.
            assert!(matches!(
                NoiseInitiator::resume(&k.device, &bad, &p),
                Err(NoiseError::LowOrderKey)
            ));
            assert!(matches!(
                NoiseInitiator::pairing(&k.device, &bad, &[1u8; 32], &p),
                Err(NoiseError::LowOrderKey)
            ));

            // As the Device's ephemeral key in msg1.
            let mut init = NoiseInitiator::resume(&k.device, &k.host_pk, &p).unwrap();
            let mut resp = NoiseResponder::resume(&k.host, &p).unwrap();
            let mut msg1 = init.write_msg1(b"{}").unwrap();
            msg1[..32].copy_from_slice(&bad);
            assert!(matches!(
                resp.read_msg1(&msg1),
                Err(NoiseError::LowOrderKey)
            ));

            // As the Host's ephemeral key in msg2.
            let mut init = NoiseInitiator::resume(&k.device, &k.host_pk, &p).unwrap();
            let mut resp = NoiseResponder::resume(&k.host, &p).unwrap();
            resp.read_msg1(&init.write_msg1(b"{}").unwrap()).unwrap();
            let mut msg2 = resp.write_msg2(b"{}").unwrap();
            msg2[..32].copy_from_slice(&bad);
            assert!(matches!(
                init.read_msg2(&msg2),
                Err(NoiseError::LowOrderKey)
            ));
        }
    }

    #[test]
    fn prologue_layout() {
        assert_eq!(prologue("abc", "xyz"), b"codeg-relay/1\nabc\nxyz".to_vec());
    }
}
