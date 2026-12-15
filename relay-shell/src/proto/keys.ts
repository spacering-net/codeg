import { b64uDecodeLen, concatBytes, hexDecode } from "./bytes.ts"
import { ProtoError } from "./errors.ts"

/**
 * WebCrypto cannot import raw private keys for X25519/Ed25519, only PKCS#8.
 * For these curves the PKCS#8 encoding is a fixed 16-byte DER prefix followed
 * by the 32-byte private key (RFC 8410).
 */
const X25519_PKCS8_PREFIX = hexDecode("302e020100300506032b656e04220420")
const ED25519_PKCS8_PREFIX = hexDecode("302e020100300506032b657004220420")

/** X25519 base point u = 9: DH(k, basepoint) is k's public key. */
const X25519_BASEPOINT = (() => {
  const b = new Uint8Array(32)
  b[0] = 9
  return b
})()

/**
 * An X25519 key pair as held by the protocol code. `privateKey` may be
 * non-extractable (the Shell keeps device keys that way in IndexedDB);
 * `publicKey` is always the raw 32 bytes.
 */
export interface X25519KeyPair {
  privateKey: CryptoKey
  publicKey: Uint8Array
}

/** An Ed25519 key pair; `publicKey` is the raw 32 bytes. */
export interface Ed25519KeyPair {
  privateKey: CryptoKey
  publicKey: Uint8Array
}

function requireLen(bytes: Uint8Array, len: number, what: string): void {
  if (bytes.length !== len) {
    throw new ProtoError("bad_key", `${what} must be ${len} bytes`)
  }
}

async function importX25519Public(pub: Uint8Array): Promise<CryptoKey> {
  requireLen(pub, 32, "X25519 public key")
  try {
    return await crypto.subtle.importKey(
      "raw",
      pub,
      { name: "X25519" },
      true,
      []
    )
  } catch {
    throw new ProtoError("bad_key", "X25519 public key")
  }
}

/** Raw X25519: `DH(priv, pub)`, 32 bytes. */
export async function x25519(
  privateKey: CryptoKey,
  publicKey: Uint8Array
): Promise<Uint8Array> {
  const pub = await importX25519Public(publicKey)
  try {
    return new Uint8Array(
      await crypto.subtle.deriveBits(
        { name: "X25519", public: pub },
        privateKey,
        256
      )
    )
  } catch {
    // WebCrypto refuses an all-zero result (a low-order peer point).
    throw new ProtoError("bad_key", "X25519 agreement failed")
  }
}

/**
 * Imports a raw 32-byte X25519 private key. The public key is computed as
 * `X25519(k, 9)`, which works even when the imported key is non-extractable.
 */
export async function x25519FromPrivate(
  raw: Uint8Array,
  extractable = false
): Promise<X25519KeyPair> {
  requireLen(raw, 32, "X25519 private key")
  let privateKey: CryptoKey
  try {
    privateKey = await crypto.subtle.importKey(
      "pkcs8",
      concatBytes(X25519_PKCS8_PREFIX, raw),
      { name: "X25519" },
      extractable,
      ["deriveBits"]
    )
  } catch {
    throw new ProtoError("bad_key", "X25519 private key")
  }
  const publicKey = await x25519(privateKey, X25519_BASEPOINT)
  return { privateKey, publicKey }
}

/** Generates an X25519 key pair (non-extractable private key by default). */
export async function generateX25519(
  extractable = false
): Promise<X25519KeyPair> {
  const pair = (await crypto.subtle.generateKey(
    { name: "X25519" },
    extractable,
    ["deriveBits"]
  )) as CryptoKeyPair
  const publicKey = new Uint8Array(
    await crypto.subtle.exportKey("raw", pair.publicKey)
  )
  return { privateKey: pair.privateKey, publicKey }
}

/** Exports the raw private key of an extractable X25519 or Ed25519 key. */
export async function exportRawPrivate(key: CryptoKey): Promise<Uint8Array> {
  const jwk = await crypto.subtle.exportKey("jwk", key)
  if (typeof jwk.d !== "string") {
    throw new ProtoError("bad_key", "not a private OKP key")
  }
  return b64uDecodeLen(jwk.d, 32)
}

/**
 * Imports a 32-byte Ed25519 seed. The public key is read back through JWK,
 * which needs an extractable key; when `extractable` is false the key is
 * re-imported non-extractable afterwards.
 */
export async function ed25519FromSeed(
  seed: Uint8Array,
  extractable = false
): Promise<Ed25519KeyPair> {
  requireLen(seed, 32, "Ed25519 seed")
  const pkcs8 = concatBytes(ED25519_PKCS8_PREFIX, seed)
  let privateKey: CryptoKey
  try {
    privateKey = await crypto.subtle.importKey(
      "pkcs8",
      pkcs8,
      { name: "Ed25519" },
      true,
      ["sign"]
    )
  } catch {
    throw new ProtoError("bad_key", "Ed25519 seed")
  }
  const jwk = await crypto.subtle.exportKey("jwk", privateKey)
  if (typeof jwk.x !== "string") {
    throw new ProtoError("bad_key", "Ed25519 public key unavailable")
  }
  const publicKey = b64uDecodeLen(jwk.x, 32)
  if (!extractable) {
    privateKey = await crypto.subtle.importKey(
      "pkcs8",
      pkcs8,
      { name: "Ed25519" },
      false,
      ["sign"]
    )
  }
  return { privateKey, publicKey }
}

/** Generates an Ed25519 key pair (non-extractable private key by default). */
export async function generateEd25519(
  extractable = false
): Promise<Ed25519KeyPair> {
  const pair = await crypto.subtle.generateKey("Ed25519", extractable, [
    "sign",
    "verify",
  ])
  const publicKey = new Uint8Array(
    await crypto.subtle.exportKey("raw", pair.publicKey)
  )
  return { privateKey: pair.privateKey, publicKey }
}

export async function ed25519Sign(
  privateKey: CryptoKey,
  message: Uint8Array
): Promise<Uint8Array> {
  return new Uint8Array(
    await crypto.subtle.sign({ name: "Ed25519" }, privateKey, message)
  )
}

/** Returns false (never throws) for malformed keys or signatures. */
export async function ed25519Verify(
  publicKey: Uint8Array,
  message: Uint8Array,
  signature: Uint8Array
): Promise<boolean> {
  if (publicKey.length !== 32 || signature.length !== 64) return false
  try {
    const key = await crypto.subtle.importKey(
      "raw",
      publicKey,
      { name: "Ed25519" },
      true,
      ["verify"]
    )
    return await crypto.subtle.verify(
      { name: "Ed25519" },
      key,
      signature,
      message
    )
  } catch {
    return false
  }
}
