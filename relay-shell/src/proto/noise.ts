/**
 * Noise revision 34, exactly two protocols:
 *
 *   Noise_IKpsk1_25519_AESGCM_SHA256  (pairing)
 *   Noise_IK_25519_AESGCM_SHA256      (resume)
 *
 * IK:  <- s
 *      ...
 *      -> e, es, s, ss          (IKpsk1 appends `psk` to this message)
 *      <- e, ee, se
 *
 * Both roles are implemented: the Device is the initiator, the responder is
 * used by tests and the vector generator. Everything is WebCrypto, so every
 * step is async; the handshake objects must be driven strictly in order.
 */
import { concatBytes, sha256, utf8Encode } from "./bytes.ts"
import { ProtoError } from "./errors.ts"
import { noiseHkdf } from "./hkdf.ts"
import {
  generateX25519,
  x25519,
  x25519FromPrivate,
  type X25519KeyPair,
} from "./keys.ts"
import { MAX_FRAME_PLAINTEXT, MAX_NOISE_MESSAGE } from "./wire.ts"

export type NoisePattern = "IKpsk1" | "IK"

export const NOISE_PROTOCOL_NAMES = {
  IKpsk1: "Noise_IKpsk1_25519_AESGCM_SHA256",
  IK: "Noise_IK_25519_AESGCM_SHA256",
} as const

/**
 * A static or ephemeral X25519 key: raw 32 private-key bytes (tests,
 * vectors) or an already imported pair (the Shell's non-extractable device
 * key from IndexedDB together with its raw public key).
 */
export type X25519KeyInput = Uint8Array | X25519KeyPair

const DH_LEN = 32
const TAG_LEN = 16
const HASH_LEN = 32
const EMPTY = new Uint8Array(0)

/** `prologue = UTF8("codeg-relay/1\n" + hostId + "\n" + connId)` (§9.2). */
export function noisePrologue(hostId: string, connId: string): Uint8Array {
  return utf8Encode(`codeg-relay/1\n${hostId}\n${connId}`)
}

async function toKeyPair(input: X25519KeyInput): Promise<X25519KeyPair> {
  return input instanceof Uint8Array ? x25519FromPrivate(input) : input
}

/** AES-GCM nonce: 4 zero bytes || 64-bit big-endian counter. */
function nonceBytes(n: number): Uint8Array {
  const iv = new Uint8Array(12)
  const view = new DataView(iv.buffer)
  view.setUint32(4, Math.floor(n / 0x100000000), false)
  view.setUint32(8, n >>> 0, false)
  return iv
}

/** The nonce 2^64 - 1, reserved by Noise for `Rekey()`. */
const REKEY_NONCE = (() => {
  const iv = new Uint8Array(12)
  iv.fill(0xff, 4)
  return iv
})()

function importAesKey(raw: Uint8Array): Promise<CryptoKey> {
  return crypto.subtle.importKey("raw", raw, { name: "AES-GCM" }, false, [
    "encrypt",
    "decrypt",
  ])
}

/**
 * Noise CipherState. Operations are queued in call order so that callers may
 * fire `encrypt` calls without awaiting each one: the nonce each message gets
 * (and the key a `rekey()` replaces) follows the order of the calls, not the
 * order in which WebCrypto happens to resolve.
 */
class CipherState {
  private key: CryptoKey | null = null
  private n = 0
  private queue: Promise<unknown> = Promise.resolve()

  async initializeKey(raw: Uint8Array): Promise<void> {
    this.key = await importAesKey(raw)
    this.n = 0
  }

  private serial<T>(op: () => Promise<T>): Promise<T> {
    const result = this.queue.then(op)
    this.queue = result.catch(() => undefined)
    return result
  }

  encryptWithAd(ad: Uint8Array, plaintext: Uint8Array): Promise<Uint8Array> {
    return this.serial(async () => {
      const key = this.key
      if (!key) return plaintext
      // Counters stay exact up to 2^53; nobody sends that many messages.
      if (this.n >= Number.MAX_SAFE_INTEGER) {
        throw new ProtoError("nonce_exhausted")
      }
      const iv = nonceBytes(this.n)
      const out = await crypto.subtle.encrypt(
        { name: "AES-GCM", iv, additionalData: ad, tagLength: 128 },
        key,
        plaintext
      )
      this.n += 1
      return new Uint8Array(out)
    })
  }

  decryptWithAd(ad: Uint8Array, ciphertext: Uint8Array): Promise<Uint8Array> {
    return this.serial(async () => {
      const key = this.key
      if (!key) return ciphertext
      if (this.n >= Number.MAX_SAFE_INTEGER) {
        throw new ProtoError("nonce_exhausted")
      }
      if (ciphertext.length < TAG_LEN) {
        throw new ProtoError("decrypt_failed", "shorter than the tag")
      }
      let out: ArrayBuffer
      try {
        out = await crypto.subtle.decrypt(
          {
            name: "AES-GCM",
            iv: nonceBytes(this.n),
            additionalData: ad,
            tagLength: 128,
          },
          key,
          ciphertext
        )
      } catch {
        // Per Noise, n is not incremented on an authentication failure.
        throw new ProtoError("decrypt_failed")
      }
      this.n += 1
      return new Uint8Array(out)
    })
  }

  /** `k = first 32 bytes of ENCRYPT(k, 2^64-1, empty, 32 zero bytes)`. */
  rekey(): Promise<void> {
    return this.serial(async () => {
      const key = this.key
      if (!key) throw new ProtoError("handshake_state", "rekey without key")
      const out = await crypto.subtle.encrypt(
        {
          name: "AES-GCM",
          iv: REKEY_NONCE,
          additionalData: EMPTY,
          tagLength: 128,
        },
        key,
        new Uint8Array(32)
      )
      this.key = await importAesKey(new Uint8Array(out, 0, 32))
    })
  }
}

class SymmetricState {
  ck: Uint8Array
  h: Uint8Array
  readonly cipher = new CipherState()

  private constructor(h: Uint8Array) {
    this.h = h
    this.ck = h
  }

  static async initialize(protocolName: string): Promise<SymmetricState> {
    const name = utf8Encode(protocolName)
    let h: Uint8Array
    if (name.length <= HASH_LEN) {
      h = new Uint8Array(HASH_LEN)
      h.set(name)
    } else {
      h = await sha256(name)
    }
    return new SymmetricState(h)
  }

  async mixHash(data: Uint8Array): Promise<void> {
    this.h = await sha256(concatBytes(this.h, data))
  }

  async mixKey(ikm: Uint8Array): Promise<void> {
    const [ck, tempK] = await noiseHkdf(this.ck, ikm, 2)
    this.ck = ck
    await this.cipher.initializeKey(tempK)
  }

  async mixKeyAndHash(ikm: Uint8Array): Promise<void> {
    const [ck, tempH, tempK] = await noiseHkdf(this.ck, ikm, 3)
    this.ck = ck
    await this.mixHash(tempH)
    await this.cipher.initializeKey(tempK)
  }

  async encryptAndHash(plaintext: Uint8Array): Promise<Uint8Array> {
    const ciphertext = await this.cipher.encryptWithAd(this.h, plaintext)
    await this.mixHash(ciphertext)
    return ciphertext
  }

  async decryptAndHash(ciphertext: Uint8Array): Promise<Uint8Array> {
    const plaintext = await this.cipher.decryptWithAd(this.h, ciphertext)
    await this.mixHash(ciphertext)
    return plaintext
  }

  async split(): Promise<[CipherState, CipherState]> {
    const [k1, k2] = await noiseHkdf(this.ck, EMPTY, 2)
    const c1 = new CipherState()
    const c2 = new CipherState()
    await c1.initializeKey(k1)
    await c2.initializeKey(k2)
    return [c1, c2]
  }
}

/**
 * A finished Noise session. `encrypt`/`decrypt` may be called without
 * awaiting the previous call (they are queued per direction), but a
 * receiver must handle a decrypted tunnel `REKEY` frame — i.e. call
 * `rekeyIncoming()` — before it asks to decrypt the next message.
 */
export class NoiseTransport {
  readonly handshakeHash: Uint8Array
  private readonly sendCipher: CipherState
  private readonly recvCipher: CipherState

  /** Internal: obtained from a completed handshake, never built directly. */
  constructor(send: CipherState, recv: CipherState, handshakeHash: Uint8Array) {
    this.sendCipher = send
    this.recvCipher = recv
    this.handshakeHash = handshakeHash
  }

  /** Encrypts one transport message (plaintext ≤ 65519 bytes). */
  encrypt(plaintext: Uint8Array): Promise<Uint8Array> {
    if (plaintext.length > MAX_FRAME_PLAINTEXT) {
      return Promise.reject(
        new ProtoError("too_large", "Noise plaintext over 65519 bytes")
      )
    }
    return this.sendCipher.encryptWithAd(EMPTY, plaintext)
  }

  /** Decrypts one transport message (ciphertext ≤ 65535 bytes). */
  decrypt(ciphertext: Uint8Array): Promise<Uint8Array> {
    if (ciphertext.length > MAX_NOISE_MESSAGE) {
      return Promise.reject(
        new ProtoError("too_large", "Noise message over 65535 bytes")
      )
    }
    return this.recvCipher.decryptWithAd(EMPTY, ciphertext)
  }

  /** Noise `Rekey()` on the sending cipher; queued after earlier encrypts. */
  rekeyOutgoing(): Promise<void> {
    return this.sendCipher.rekey()
  }

  /** Noise `Rekey()` on the receiving cipher; queued after earlier decrypts. */
  rekeyIncoming(): Promise<void> {
    return this.recvCipher.rekey()
  }
}

export interface NoiseHandshakeResult {
  /** The peer's handshake payload of the final message. */
  payload: Uint8Array
  /** Noise `h` after the last handshake message (input of the SAS). */
  handshakeHash: Uint8Array
  transport: NoiseTransport
}

export interface NoiseMessage1Result {
  /** The initiator's handshake payload. */
  payload: Uint8Array
  /** The initiator's static public key, authenticated by the handshake. */
  remoteStatic: Uint8Array
}

export interface NoiseResponderResult {
  /** Message 2, to be sent to the initiator. */
  message: Uint8Array
  handshakeHash: Uint8Array
  transport: NoiseTransport
}

export interface NoiseCommonOptions {
  pattern: NoisePattern
  prologue: Uint8Array
  /** Own static key. */
  staticKey: X25519KeyInput
  /** Required (32 bytes) for `IKpsk1`, must be absent for `IK`. */
  psk?: Uint8Array | null
  /** Fixed ephemeral key, for test vectors only. */
  ephemeral?: X25519KeyInput
}

export interface NoiseInitiatorOptions extends NoiseCommonOptions {
  /** The responder's static public key (`hostNoisePk`), 32 bytes. */
  remoteStatic: Uint8Array
}

export type NoiseResponderOptions = NoiseCommonOptions

function checkPsk(pattern: NoisePattern, psk: Uint8Array | null | undefined) {
  if (pattern === "IKpsk1") {
    if (!psk || psk.length !== 32) {
      throw new ProtoError("bad_key", "IKpsk1 needs a 32-byte PSK")
    }
    return psk
  }
  if (psk) throw new ProtoError("bad_key", "IK takes no PSK")
  return null
}

function checkPayload(payload: Uint8Array, overhead: number): void {
  if (payload.length + overhead > MAX_NOISE_MESSAGE) {
    throw new ProtoError("too_large", "handshake message over 65535 bytes")
  }
}

async function setup(
  opts: NoiseCommonOptions,
  responderStatic: Uint8Array
): Promise<SymmetricState> {
  const ss = await SymmetricState.initialize(NOISE_PROTOCOL_NAMES[opts.pattern])
  await ss.mixHash(opts.prologue)
  // Pre-message `<- s`.
  await ss.mixHash(responderStatic)
  return ss
}

/** Device side of the handshake. */
export class NoiseInitiator {
  private readonly ss: SymmetricState
  private readonly s: X25519KeyPair
  private readonly e: X25519KeyPair
  private readonly rs: Uint8Array
  private readonly psk: Uint8Array | null
  private step: "msg1" | "msg2" | "done" | "failed" = "msg1"

  private constructor(
    ss: SymmetricState,
    s: X25519KeyPair,
    e: X25519KeyPair,
    rs: Uint8Array,
    psk: Uint8Array | null
  ) {
    this.ss = ss
    this.s = s
    this.e = e
    this.rs = rs
    this.psk = psk
  }

  static async create(opts: NoiseInitiatorOptions): Promise<NoiseInitiator> {
    const psk = checkPsk(opts.pattern, opts.psk)
    if (opts.remoteStatic.length !== DH_LEN) {
      throw new ProtoError("bad_key", "remote static key must be 32 bytes")
    }
    const s = await toKeyPair(opts.staticKey)
    const e = opts.ephemeral
      ? await toKeyPair(opts.ephemeral)
      : await generateX25519()
    const ss = await setup(opts, opts.remoteStatic)
    return new NoiseInitiator(ss, s, e, opts.remoteStatic.slice(), psk)
  }

  /** The initiator's own static public key (sent encrypted in msg1). */
  get staticPublicKey(): Uint8Array {
    return this.s.publicKey
  }

  /** `-> e, es, s, ss[, psk]` + payload. */
  async writeMessage1(payload: Uint8Array): Promise<Uint8Array> {
    if (this.step !== "msg1") throw new ProtoError("handshake_state")
    checkPayload(payload, DH_LEN + DH_LEN + TAG_LEN + TAG_LEN)
    this.step = "failed"
    const { ss, e, s, rs } = this
    await ss.mixHash(e.publicKey)
    if (this.psk) await ss.mixKey(e.publicKey)
    await ss.mixKey(await x25519(e.privateKey, rs))
    const encS = await ss.encryptAndHash(s.publicKey)
    await ss.mixKey(await x25519(s.privateKey, rs))
    if (this.psk) await ss.mixKeyAndHash(this.psk)
    const encPayload = await ss.encryptAndHash(payload)
    this.step = "msg2"
    return concatBytes(e.publicKey, encS, encPayload)
  }

  /** `<- e, ee, se` + payload; completes the handshake. */
  async readMessage2(message: Uint8Array): Promise<NoiseHandshakeResult> {
    if (this.step !== "msg2") throw new ProtoError("handshake_state")
    this.step = "failed"
    if (message.length < DH_LEN + TAG_LEN) {
      throw new ProtoError("decrypt_failed", "message 2 too short")
    }
    if (message.length > MAX_NOISE_MESSAGE) {
      throw new ProtoError("too_large", "message 2 over 65535 bytes")
    }
    const { ss, e, s } = this
    const re = message.slice(0, DH_LEN)
    await ss.mixHash(re)
    if (this.psk) await ss.mixKey(re)
    await ss.mixKey(await x25519(e.privateKey, re))
    await ss.mixKey(await x25519(s.privateKey, re))
    const payload = await ss.decryptAndHash(message.subarray(DH_LEN))
    const [c1, c2] = await ss.split()
    this.step = "done"
    const handshakeHash = ss.h
    return {
      payload,
      handshakeHash,
      transport: new NoiseTransport(c1, c2, handshakeHash),
    }
  }
}

/** Host side of the handshake (tests, vectors, a TS test host). */
export class NoiseResponder {
  private readonly ss: SymmetricState
  private readonly s: X25519KeyPair
  private readonly e: X25519KeyPair
  private readonly psk: Uint8Array | null
  private re: Uint8Array | null = null
  private rs: Uint8Array | null = null
  private step: "msg1" | "msg2" | "done" | "failed" = "msg1"

  private constructor(
    ss: SymmetricState,
    s: X25519KeyPair,
    e: X25519KeyPair,
    psk: Uint8Array | null
  ) {
    this.ss = ss
    this.s = s
    this.e = e
    this.psk = psk
  }

  static async create(opts: NoiseResponderOptions): Promise<NoiseResponder> {
    const psk = checkPsk(opts.pattern, opts.psk)
    const s = await toKeyPair(opts.staticKey)
    const e = opts.ephemeral
      ? await toKeyPair(opts.ephemeral)
      : await generateX25519()
    const ss = await setup(opts, s.publicKey)
    return new NoiseResponder(ss, s, e, psk)
  }

  /** Reads msg1; returns its payload and the initiator's static key. */
  async readMessage1(message: Uint8Array): Promise<NoiseMessage1Result> {
    if (this.step !== "msg1") throw new ProtoError("handshake_state")
    this.step = "failed"
    if (message.length < DH_LEN + DH_LEN + TAG_LEN + TAG_LEN) {
      throw new ProtoError("decrypt_failed", "message 1 too short")
    }
    if (message.length > MAX_NOISE_MESSAGE) {
      throw new ProtoError("too_large", "message 1 over 65535 bytes")
    }
    const { ss, s } = this
    const re = message.slice(0, DH_LEN)
    await ss.mixHash(re)
    if (this.psk) await ss.mixKey(re)
    await ss.mixKey(await x25519(s.privateKey, re))
    const rs = await ss.decryptAndHash(
      message.subarray(DH_LEN, DH_LEN + DH_LEN + TAG_LEN)
    )
    await ss.mixKey(await x25519(s.privateKey, rs))
    if (this.psk) await ss.mixKeyAndHash(this.psk)
    const payload = await ss.decryptAndHash(
      message.subarray(DH_LEN + DH_LEN + TAG_LEN)
    )
    this.re = re
    this.rs = rs
    this.step = "msg2"
    return { payload, remoteStatic: rs }
  }

  /** Writes msg2; completes the handshake. */
  async writeMessage2(payload: Uint8Array): Promise<NoiseResponderResult> {
    const re = this.re
    const rs = this.rs
    if (this.step !== "msg2" || !re || !rs) {
      throw new ProtoError("handshake_state")
    }
    checkPayload(payload, DH_LEN + TAG_LEN)
    this.step = "failed"
    const { ss, e } = this
    await ss.mixHash(e.publicKey)
    if (this.psk) await ss.mixKey(e.publicKey)
    await ss.mixKey(await x25519(e.privateKey, re))
    await ss.mixKey(await x25519(e.privateKey, rs))
    const encPayload = await ss.encryptAndHash(payload)
    const [c1, c2] = await ss.split()
    this.step = "done"
    const handshakeHash = ss.h
    return {
      message: concatBytes(e.publicKey, encPayload),
      handshakeHash,
      transport: new NoiseTransport(c2, c1, handshakeHash),
    }
  }
}
