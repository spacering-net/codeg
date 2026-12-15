import { ProtoError } from "./errors.ts"

const B64U_ALPHABET =
  "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"

const B64U_LOOKUP: Int16Array = (() => {
  const table = new Int16Array(128).fill(-1)
  for (let i = 0; i < B64U_ALPHABET.length; i++) {
    table[B64U_ALPHABET.charCodeAt(i)] = i
  }
  return table
})()

/** Base64url (RFC 4648 §5) without padding. */
export function b64uEncode(bytes: Uint8Array): string {
  let out = ""
  let i = 0
  for (; i + 2 < bytes.length; i += 3) {
    const n = (bytes[i] << 16) | (bytes[i + 1] << 8) | bytes[i + 2]
    out +=
      B64U_ALPHABET[(n >> 18) & 63] +
      B64U_ALPHABET[(n >> 12) & 63] +
      B64U_ALPHABET[(n >> 6) & 63] +
      B64U_ALPHABET[n & 63]
  }
  const rest = bytes.length - i
  if (rest === 1) {
    const n = bytes[i] << 16
    out += B64U_ALPHABET[(n >> 18) & 63] + B64U_ALPHABET[(n >> 12) & 63]
  } else if (rest === 2) {
    const n = (bytes[i] << 16) | (bytes[i + 1] << 8)
    out +=
      B64U_ALPHABET[(n >> 18) & 63] +
      B64U_ALPHABET[(n >> 12) & 63] +
      B64U_ALPHABET[(n >> 6) & 63]
  }
  return out
}

/**
 * Strict base64url decoder: rejects padding, characters outside the url-safe
 * alphabet, impossible lengths and non-zero trailing bits, so that every
 * value has exactly one accepted encoding (the Rust side uses the same rule).
 */
export function b64uDecode(text: string): Uint8Array {
  const len = text.length
  if (len % 4 === 1) {
    throw new ProtoError("bad_encoding", "base64url length")
  }
  const vals = new Uint8Array(len)
  for (let i = 0; i < len; i++) {
    const c = text.charCodeAt(i)
    const v = c < 128 ? B64U_LOOKUP[c] : -1
    if (v < 0) {
      throw new ProtoError("bad_encoding", "base64url character")
    }
    vals[i] = v
  }
  const full = Math.floor(len / 4)
  const rest = len % 4
  const out = new Uint8Array(full * 3 + (rest === 0 ? 0 : rest - 1))
  let o = 0
  let i = 0
  for (let g = 0; g < full; g++, i += 4) {
    const n =
      (vals[i] << 18) | (vals[i + 1] << 12) | (vals[i + 2] << 6) | vals[i + 3]
    out[o++] = (n >> 16) & 255
    out[o++] = (n >> 8) & 255
    out[o++] = n & 255
  }
  if (rest === 2) {
    if ((vals[i + 1] & 0x0f) !== 0) {
      throw new ProtoError("bad_encoding", "base64url trailing bits")
    }
    out[o] = (vals[i] << 2) | (vals[i + 1] >> 4)
  } else if (rest === 3) {
    if ((vals[i + 2] & 0x03) !== 0) {
      throw new ProtoError("bad_encoding", "base64url trailing bits")
    }
    const n = (vals[i] << 12) | (vals[i + 1] << 6) | vals[i + 2]
    out[o] = (n >> 10) & 255
    out[o + 1] = (n >> 2) & 255
  }
  return out
}

/** Decodes base64url and requires an exact byte length. */
export function b64uDecodeLen(text: string, len: number): Uint8Array {
  const bytes = b64uDecode(text)
  if (bytes.length !== len) {
    throw new ProtoError(
      "bad_encoding",
      `expected ${len} bytes, got ${bytes.length}`
    )
  }
  return bytes
}

const HEX = "0123456789abcdef"

/** Lowercase hex. */
export function hexEncode(bytes: Uint8Array): string {
  let out = ""
  for (let i = 0; i < bytes.length; i++) {
    out += HEX[bytes[i] >> 4] + HEX[bytes[i] & 15]
  }
  return out
}

/** Hex decoder (either case); rejects odd lengths and non-hex characters. */
export function hexDecode(text: string): Uint8Array {
  if (text.length % 2 !== 0 || !/^[0-9a-fA-F]*$/.test(text)) {
    throw new ProtoError("bad_encoding", "hex")
  }
  const out = new Uint8Array(text.length / 2)
  for (let i = 0; i < out.length; i++) {
    out[i] = parseInt(text.slice(i * 2, i * 2 + 2), 16)
  }
  return out
}

const encoder = new TextEncoder()
const strictDecoder = new TextDecoder("utf-8", { fatal: true })

export function utf8Encode(text: string): Uint8Array {
  return encoder.encode(text)
}

/** Strict UTF-8 decoding: invalid sequences are an error, not U+FFFD. */
export function utf8Decode(bytes: Uint8Array): string {
  try {
    return strictDecoder.decode(bytes)
  } catch {
    throw new ProtoError("bad_encoding", "utf-8")
  }
}

export function concatBytes(...parts: Uint8Array[]): Uint8Array {
  let total = 0
  for (const p of parts) total += p.length
  const out = new Uint8Array(total)
  let o = 0
  for (const p of parts) {
    out.set(p, o)
    o += p.length
  }
  return out
}

/**
 * Equality whose running time depends only on the lengths, used wherever a
 * secret-derived value is compared.
 */
export function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false
  let diff = 0
  for (let i = 0; i < a.length; i++) diff |= a[i] ^ b[i]
  return diff === 0
}

export function randomBytes(len: number): Uint8Array {
  const out = new Uint8Array(len)
  crypto.getRandomValues(out)
  return out
}

export function u32be(n: number): Uint8Array {
  const out = new Uint8Array(4)
  new DataView(out.buffer).setUint32(0, n >>> 0, false)
  return out
}

export function readU32be(bytes: Uint8Array, offset: number): number {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  return view.getUint32(offset, false)
}

export async function sha256(data: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.digest("SHA-256", data))
}
