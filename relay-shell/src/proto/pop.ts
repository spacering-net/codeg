/**
 * Ed25519 proofs of possession made by the Host identity: the relay login
 * signature (protocol §3.1), the SpaceRing registration (§8.3) and the
 * binding of the Host's Noise static key to that identity (msg2, §9.2).
 */
import { concatBytes, utf8Encode } from "./bytes.ts"
import { ProtoError } from "./errors.ts"
import { ed25519Sign, ed25519Verify } from "./keys.ts"

/**
 * `UTF8("codeg-relay/1\n" + relayOrigin + "\n") || nonce` — `relayOrigin`
 * must already be normalized, the nonce is the relay's 32 raw bytes.
 */
export function popMessage(relayOrigin: string, nonce: Uint8Array): Uint8Array {
  if (nonce.length !== 32) {
    throw new ProtoError("bad_message", "login nonce must be 32 bytes")
  }
  return concatBytes(utf8Encode(`codeg-relay/1\n${relayOrigin}\n`), nonce)
}

/**
 * `UTF8("codeg-relay/register\n" + srn + "\n" + hostId + "\n" + ts)` with
 * `srn` and `ts` in decimal.
 */
export function registerMessage(
  srn: string | number,
  hostId: string,
  ts: number
): Uint8Array {
  if (!Number.isSafeInteger(ts)) {
    throw new ProtoError("bad_message", "ts must be an integer")
  }
  return utf8Encode(`codeg-relay/register\n${srn}\n${hostId}\n${ts}`)
}

export async function signPop(
  privateKey: CryptoKey,
  relayOrigin: string,
  nonce: Uint8Array
): Promise<Uint8Array> {
  return ed25519Sign(privateKey, popMessage(relayOrigin, nonce))
}

export async function verifyPop(
  publicKey: Uint8Array,
  relayOrigin: string,
  nonce: Uint8Array,
  signature: Uint8Array
): Promise<boolean> {
  return ed25519Verify(publicKey, popMessage(relayOrigin, nonce), signature)
}

export async function signRegister(
  privateKey: CryptoKey,
  srn: string | number,
  hostId: string,
  ts: number
): Promise<Uint8Array> {
  return ed25519Sign(privateKey, registerMessage(srn, hostId, ts))
}

export async function verifyRegister(
  publicKey: Uint8Array,
  srn: string | number,
  hostId: string,
  ts: number,
  signature: Uint8Array
): Promise<boolean> {
  return ed25519Verify(publicKey, registerMessage(srn, hostId, ts), signature)
}

/** `UTF8("codeg-relay/noise\n") || hostNoisePk` (the 32-byte X25519 key). */
export function noiseBindingMessage(hostNoisePk: Uint8Array): Uint8Array {
  if (hostNoisePk.length !== 32) {
    throw new ProtoError("bad_key", "Noise public key must be 32 bytes")
  }
  return concatBytes(utf8Encode("codeg-relay/noise\n"), hostNoisePk)
}

/** msg2 `noiseSig`; the Shell only verifies, this serves tests and vectors. */
export async function signNoiseBinding(
  privateKey: CryptoKey,
  hostNoisePk: Uint8Array
): Promise<Uint8Array> {
  return ed25519Sign(privateKey, noiseBindingMessage(hostNoisePk))
}

/**
 * Whether `sig` is `hostPk`'s signature over `hostNoisePk`, i.e. the Noise
 * key the handshake ran with belongs to the Ed25519 identity `hostPk`. The
 * caller still checks `hostIdFromPk(hostPk)` against the expected host id.
 * Returns false (never throws) for keys or signatures of the wrong length.
 */
export async function verifyNoiseBinding(
  hostPk: Uint8Array,
  hostNoisePk: Uint8Array,
  sig: Uint8Array
): Promise<boolean> {
  if (hostNoisePk.length !== 32) return false
  return ed25519Verify(hostPk, noiseBindingMessage(hostNoisePk), sig)
}
