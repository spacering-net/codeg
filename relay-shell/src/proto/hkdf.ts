import { concatBytes, utf8Encode } from "./bytes.ts"
import { ProtoError } from "./errors.ts"

const HASH_LEN = 32

/**
 * HMAC-SHA256. WebCrypto refuses zero-length HMAC keys, so an empty key is
 * replaced by 32 zero bytes, which HMAC treats identically (keys shorter
 * than the block size are zero-padded either way).
 */
export async function hmacSha256(
  key: Uint8Array,
  data: Uint8Array
): Promise<Uint8Array> {
  const k = await crypto.subtle.importKey(
    "raw",
    key.length === 0 ? new Uint8Array(HASH_LEN) : key,
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"]
  )
  return new Uint8Array(await crypto.subtle.sign("HMAC", k, data))
}

/**
 * `HKDF(ikm, info, L)` of protocol §1: RFC 5869 HKDF-SHA256 with an empty
 * salt and `info` given as a string (UTF-8) or raw bytes.
 */
export async function hkdf(
  ikm: Uint8Array,
  info: string | Uint8Array,
  len: number
): Promise<Uint8Array> {
  if (!Number.isInteger(len) || len < 0 || len > 255 * HASH_LEN) {
    throw new ProtoError("bad_message", "HKDF output length")
  }
  const infoBytes = typeof info === "string" ? utf8Encode(info) : info
  const prk = await hmacSha256(new Uint8Array(0), ikm)
  const out = new Uint8Array(len)
  let prev: Uint8Array = new Uint8Array(0)
  let offset = 0
  for (let i = 1; offset < len; i++) {
    prev = await hmacSha256(prk, concatBytes(prev, infoBytes, Uint8Array.of(i)))
    const take = Math.min(prev.length, len - offset)
    out.set(prev.subarray(0, take), offset)
    offset += take
  }
  return out
}

/**
 * The Noise specification's `HKDF(chaining_key, input_key_material,
 * num_outputs)` (rev 34 §4.3), returning 2 or 3 outputs of 32 bytes.
 */
export async function noiseHkdf(
  chainingKey: Uint8Array,
  ikm: Uint8Array,
  outputs: 2 | 3
): Promise<Uint8Array[]> {
  const tempKey = await hmacSha256(chainingKey, ikm)
  const out1 = await hmacSha256(tempKey, Uint8Array.of(0x01))
  const out2 = await hmacSha256(tempKey, concatBytes(out1, Uint8Array.of(0x02)))
  if (outputs === 2) return [out1, out2]
  const out3 = await hmacSha256(tempKey, concatBytes(out2, Uint8Array.of(0x03)))
  return [out1, out2, out3]
}
