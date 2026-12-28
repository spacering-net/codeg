//! The signature of Claude's release manifest, checked with the vendor's key.
//!
//! Accepts the one shape the vendor publishes and refuses every other: a
//! detached OpenPGP signature (RFC 4880) of version 4 over a binary document,
//! RSA with SHA-512, armored or not, that names its key. The key is compiled
//! in and never fetched: whoever can replace a release on the server can
//! replace a key beside it.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ring::digest::{digest, SHA1_FOR_LEGACY_USE_ONLY};
use ring::signature::{RsaPublicKeyComponents, RSA_PKCS1_2048_8192_SHA512};

use super::install::{SignatureError, SignatureVerifier};

/// The most a signature may weigh; the vendor's is under 1 KiB.
const SIGNATURE_LIMIT: usize = 16 * 1024;

// Packet tags (RFC 4880 4.3).
const SIGNATURE_PACKET: u8 = 2;
const PUBLIC_KEY_PACKET: u8 = 6;
// What a signature is over (5.2.1), its algorithms (9.1, 9.4).
const BINARY_DOCUMENT: u8 = 0;
const RSA: u8 = 1;
const SHA512: u8 = 10;
// Subpackets (5.2.3.1; the fingerprint is RFC 9580's). A critical one must be
// refused by who doesn't know it.
const CREATED: u8 = 2;
const EXPIRES: u8 = 3;
const ISSUER: u8 = 16;
const ISSUER_FINGERPRINT: u8 = 33;
const CRITICAL: u8 = 0x80;

/// A vendor's public key, armored.
pub(crate) struct ReleaseKey(pub(super) &'static str);

impl ReleaseKey {
    /// The key at <https://downloads.claude.ai/keys/claude-code.asc>. The
    /// catalog names its fingerprint (`signing_key`).
    pub(crate) const CLAUDE: Self = Self(include_str!(
        "../../../codeg-core/src/agents/catalog/data/claude-code-release.asc"
    ));
}

impl SignatureVerifier for ReleaseKey {
    fn verify(
        &self,
        data: &[u8],
        signature: &[u8],
        fingerprint: &str,
    ) -> Result<(), SignatureError> {
        let unreadable = || SignatureError::Unreadable("not an OpenPGP signature".to_owned());
        let unsupported = |why: String| Err(SignatureError::Unsupported(why));

        let wanted: String = fingerprint.split_whitespace().collect();
        let Some(key) = PublicKey::read(self.0)
            .filter(|key| hex(&key.fingerprint).eq_ignore_ascii_case(&wanted))
        else {
            return unsupported(format!("it has no key {fingerprint}"));
        };
        if signature.len() > SIGNATURE_LIMIT {
            return Err(unreadable());
        }
        let unarmored = std::str::from_utf8(signature)
            .ok()
            .and_then(|text| dearmor(text, "SIGNATURE"));
        let body = match packet(unarmored.as_deref().unwrap_or(signature)) {
            Some((SIGNATURE_PACKET, body, [])) => body,
            _ => return Err(unreadable()),
        };
        // The other versions are laid out differently.
        let version = *body.first().ok_or_else(unreadable)?;
        if version != 4 {
            return unsupported(format!("signature version {version}"));
        }
        let Signature {
            made_as,
            hashed,
            issuer,
            demands,
            mut fields,
        } = Signature::read(body).ok_or_else(unreadable)?;
        // Whose it is comes first: a new key may well be of another kind.
        match issuer {
            Some(issuer) if issuer == key.fingerprint => {}
            Some(issuer) => return unsupported(format!("unknown key {}", hex(issuer))),
            None => return unsupported("it does not name its key".to_owned()),
        }
        if made_as != [BINARY_DOCUMENT, RSA, SHA512] {
            let [kind, algorithm, hash] = made_as;
            return unsupported(format!("type {kind}, algorithm {algorithm}, hash {hash}"));
        }
        if let Some(subpacket) = demands {
            return unsupported(format!("subpacket {subpacket}"));
        }
        let value = fields
            .integer()
            .filter(|_| fields.0.is_empty())
            .ok_or_else(unreadable)?;
        if key.signed(data, hashed, value) {
            Ok(())
        } else {
            Err(SignatureError::Mismatch)
        }
    }
}

struct PublicKey {
    fingerprint: Vec<u8>,
    modulus: Vec<u8>,
    exponent: Vec<u8>,
}

impl PublicKey {
    /// The RSA key an armored key block begins with (RFC 4880 5.5.2). The
    /// name and the key's signature of itself, which follow it, are not used:
    /// the fingerprint says it is the right one.
    fn read(armored: &str) -> Option<Self> {
        let block = dearmor(armored, "PUBLIC KEY BLOCK")?;
        let (PUBLIC_KEY_PACKET, body, _) = packet(&block)? else {
            return None;
        };
        let mut fields = Reader(body);
        let [4, _, _, _, _, RSA] = fields.array()? else {
            return None;
        };
        let modulus = fields.integer()?.to_vec();
        let exponent = fields.integer()?.to_vec();
        if !fields.0.is_empty() {
            return None;
        }
        // RFC 4880 12.2.
        let mut hashed = vec![0x99];
        hashed.extend_from_slice(&u16::try_from(body.len()).ok()?.to_be_bytes());
        hashed.extend_from_slice(body);
        let fingerprint = digest(&SHA1_FOR_LEGACY_USE_ONLY, &hashed).as_ref().to_vec();
        Some(Self {
            fingerprint,
            modulus,
            exponent,
        })
    }

    /// Whether `value` is this key's signature over `data` followed by
    /// `hashed`, what the signature says about itself (RFC 4880 5.2.4).
    fn signed(&self, data: &[u8], hashed: &[u8], value: &[u8]) -> bool {
        let mut message = data.to_vec();
        message.extend_from_slice(hashed);
        message.extend_from_slice(&[4, 0xff]);
        message.extend_from_slice(&(hashed.len() as u32).to_be_bytes());
        // OpenPGP drops leading zeros; ring wants the modulus' full width.
        let Some(dropped) = self.modulus.len().checked_sub(value.len()) else {
            return false;
        };
        let mut padded = vec![0; dropped];
        padded.extend_from_slice(value);
        RsaPublicKeyComponents {
            n: &self.modulus,
            e: &self.exponent,
        }
        .verify(&RSA_PKCS1_2048_8192_SHA512, &message, &padded)
        .is_ok()
    }
}

/// The fields of a version 4 signature (RFC 4880 5.2.3).
struct Signature<'a> {
    /// Its type, key algorithm and hash algorithm.
    made_as: [u8; 3],
    /// From the version to the last hashed subpacket: what is signed besides
    /// the data.
    hashed: &'a [u8],
    /// The fingerprint of the key it says it is by.
    issuer: Option<&'a [u8]>,
    /// A subpacket that sets a condition Codeg doesn't check.
    demands: Option<u8>,
    /// The signature itself, laid out as its algorithm has it.
    fields: Reader<'a>,
}

impl<'a> Signature<'a> {
    fn read(body: &'a [u8]) -> Option<Self> {
        let mut fields = Reader(body);
        let [_, kind, algorithm, hash] = fields.array()?;
        let length = fields.number(2)?;
        let mut subpackets = Reader(fields.take(length)?);
        let hashed = &body[..body.len() - fields.0.len()];
        let mut issuer = None;
        let mut demands = None;
        while !subpackets.0.is_empty() {
            let length = subpackets.length()?;
            let mut subpacket = Reader(subpackets.take(length)?);
            let [tag] = subpacket.array()?;
            match tag & !CRITICAL {
                CREATED | ISSUER => {}
                ISSUER_FINGERPRINT => {
                    issuer = match subpacket.0 {
                        [4, fingerprint @ ..] if fingerprint.len() == 20 => Some(fingerprint),
                        _ => None,
                    };
                }
                other if other == EXPIRES || tag & CRITICAL != 0 => demands = Some(other),
                _ => {}
            }
        }
        // The other subpackets and the first two bytes of the hash aren't
        // signed: nothing is taken from them.
        let length = fields.number(2)?;
        fields.take(length)?;
        fields.take(2)?;
        Some(Self {
            made_as: [kind, algorithm, hash],
            hashed,
            issuer,
            demands,
            fields,
        })
    }
}

/// Takes fields off the front of what it holds; `None` when that is shorter.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    /// A number of `width` bytes, at most four.
    fn number(&mut self, width: usize) -> Option<usize> {
        let mut number = 0;
        for byte in self.take(width)? {
            number = (number << 8) | usize::from(*byte);
        }
        Some(number)
    }

    /// A length of one, two or five bytes (RFC 4880 5.2.3.1).
    fn length(&mut self) -> Option<usize> {
        match self.number(1)? {
            short @ 0..=191 => Some(short),
            high @ 192..=254 => Some(((high - 192) << 8) + self.number(1)? + 192),
            _ => self.number(4),
        }
    }

    /// The bytes of a multiprecision integer, which has no leading zeros
    /// (RFC 4880 3.2).
    fn integer(&mut self) -> Option<&'a [u8]> {
        let bits = self.number(2)?;
        let value = self.take(bits.div_ceil(8))?;
        let zeros = value.first()?.leading_zeros() as usize;
        (value.len() * 8 - zeros == bits).then_some(value)
    }
}

/// The first packet's tag and body, and what follows it (RFC 4880 4.2). A
/// body sent in parts is refused.
fn packet(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let mut reader = Reader(bytes);
    let [header] = reader.array()?;
    let (tag, length) = match header {
        // The new format.
        0xc0.. => match reader.0.first()? {
            224..=254 => return None,
            _ => (header & 0x3f, reader.length()?),
        },
        // The old one, with the width of the length in the last two bits.
        0x80..=0xbf => {
            let width = match header & 3 {
                0 => 1,
                1 => 2,
                2 => 4,
                _ => return None,
            };
            ((header >> 2) & 0x0f, reader.number(width)?)
        }
        _ => return None,
    };
    let body = reader.take(length)?;
    Some((tag, body, reader.0))
}

/// The bytes in an armored `block` (RFC 4880 6.2), whatever its line ends.
pub(super) fn dearmor(text: &str, block: &str) -> Option<Vec<u8>> {
    let inside = text
        .trim()
        .strip_prefix(&format!("-----BEGIN PGP {block}-----"))?
        .strip_suffix(&format!("-----END PGP {block}-----"))?;
    let encoded: String = inside
        .lines()
        .map(str::trim)
        // The rest of the first line, then headers up to an empty line.
        .skip(1)
        .skip_while(|line| !line.is_empty())
        // The checksum after the last line adds nothing to a signature.
        .take_while(|line| !line.starts_with('='))
        .collect();
    STANDARD.decode(encoded).ok()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}
