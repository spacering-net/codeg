/**
 * Ed25519 proofs of possession made by the Host identity: the relay login
 * signature (protocol §3.1) and the SpaceRing registration (§8.3).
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
