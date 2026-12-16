// @vitest-environment node

/**
 * Recomputes every value in the shared test vectors (written by
 * relay-shell/scripts/gen-vectors.ts and also checked by the Rust crate).
 */
import { existsSync, readFileSync } from "node:fs"
import { fileURLToPath } from "node:url"

import { describe, expect, it } from "vitest"

import {
  b64uDecode,
  buildPairingLink,
  decodeFrame,
  ed25519FromSeed,
  encodeFrame,
  hexDecode,
  hexEncode,
  hkdf,
  hostIdFromPk,
  NoiseInitiator,
  NoiseResponder,
  normalizeOrigin,
  parseMsg2,
  parsePairingLink,
  sasCode,
  signNoiseBinding,
  signPop,
  signRegister,
  verifyNoiseBinding,
  verifyPop,
  verifyRegister,
  verifyRelayToken,
  x25519FromPrivate,
  type JsonObject,
  type Jwks,
  type NoisePattern,
  type OpCode,
  type PairingLinkPayload,
} from "./index.ts"

interface Vectors {
  version: number
  hostId: { ed25519Pk: string; hostId: string }[]
  hkdf: { ikm: string; info: string; len: number; okm: string }[]
  sas: { handshakeHash: string; sas: string }[]
  origin: { input: string; normalized: string }[]
  originInvalid: string[]
  frame: {
    op: number
    flags: number
    stream: number
    payload: string
    encoded: string
  }[]
  pop: { ed25519Seed: string; origin: string; nonce: string; sig: string }[]
  register: {
    ed25519Seed: string
    srn: string
    hostId: string
    ts: number
    sig: string
  }[]
  noiseBinding: { ed25519Seed: string; hostNoisePk: string; sig: string }[]
  pairingLink: { link: string; payload: PairingLinkPayload }[]
  jws: {
    jwks: Jwks
    token: string
    now: number
    issuer: string
    valid: boolean
    claims: JsonObject | null
    error: string | null
  }[]
  noise: {
    pattern: NoisePattern
    prologue: string
    psk: string | null
    initStaticPriv: string
    initEphemeralPriv: string
    respStaticPriv: string
    respEphemeralPriv: string
    msg1Payload: string
    msg2Payload: string
    msg1: string
    msg2: string
    handshakeHash: string
    transport: {
      dir: "i2r" | "r2i"
      rekeyBefore: boolean
      plaintext: string
      ciphertext: string
    }[]
  }[]
}

const VECTORS_PATH = fileURLToPath(
  new URL("../../test-vectors/vectors.json", import.meta.url)
)

function loadVectors(): Vectors {
  if (!existsSync(VECTORS_PATH)) {
    throw new Error(`missing ${VECTORS_PATH}; run gen-vectors.ts`)
  }
  return JSON.parse(readFileSync(VECTORS_PATH, "utf8")) as Vectors
}

const V = loadVectors()

describe("shared test vectors", () => {
  it("has the expected version and sections", () => {
    expect(V.version).toBe(1)
    const sections = [
      V.hostId,
      V.hkdf,
      V.sas,
      V.origin,
      V.originInvalid,
      V.frame,
      V.pop,
      V.register,
      V.noiseBinding,
      V.pairingLink,
      V.jws,
      V.noise,
    ]
    for (const section of sections) {
      expect(section.length).toBeGreaterThan(0)
    }
  })

  it("hostId", async () => {
    for (const v of V.hostId) {
      expect(await hostIdFromPk(hexDecode(v.ed25519Pk))).toBe(v.hostId)
    }
  })

  it("hkdf", async () => {
    for (const v of V.hkdf) {
      const okm = await hkdf(hexDecode(v.ikm), v.info, v.len)
      expect(hexEncode(okm)).toBe(v.okm)
    }
  })

  it("sas", async () => {
    for (const v of V.sas) {
      expect(await sasCode(hexDecode(v.handshakeHash))).toBe(v.sas)
    }
  })

  it("origin", () => {
    for (const v of V.origin) {
      expect(normalizeOrigin(v.input)).toBe(v.normalized)
    }
    for (const input of V.originInvalid) {
      expect(() => normalizeOrigin(input), JSON.stringify(input)).toThrow()
    }
  })

  it("frame", () => {
    for (const v of V.frame) {
      const payload = hexDecode(v.payload)
      const frame = {
        op: v.op as OpCode,
        flags: v.flags,
        stream: v.stream,
        payload,
      }
      expect(hexEncode(encodeFrame(frame))).toBe(v.encoded)
      expect(decodeFrame(hexDecode(v.encoded))).toEqual(frame)
    }
  })

  it("pop", async () => {
    for (const v of V.pop) {
      const key = await ed25519FromSeed(hexDecode(v.ed25519Seed))
      const nonce = hexDecode(v.nonce)
      const sig = await signPop(key.privateKey, v.origin, nonce)
      expect(hexEncode(sig)).toBe(v.sig)
      const ok = await verifyPop(key.publicKey, v.origin, nonce, sig)
      expect(ok).toBe(true)
    }
  })

  it("register", async () => {
    for (const v of V.register) {
      const key = await ed25519FromSeed(hexDecode(v.ed25519Seed))
      expect(await hostIdFromPk(key.publicKey)).toBe(v.hostId)
      const sig = await signRegister(key.privateKey, v.srn, v.hostId, v.ts)
      expect(hexEncode(sig)).toBe(v.sig)
      const pk = key.publicKey
      const ok = await verifyRegister(pk, v.srn, v.hostId, v.ts, sig)
      expect(ok).toBe(true)
    }
  })

  it("noiseBinding", async () => {
    for (const v of V.noiseBinding) {
      const key = await ed25519FromSeed(hexDecode(v.ed25519Seed))
      const noisePk = hexDecode(v.hostNoisePk)
      const sig = await signNoiseBinding(key.privateKey, noisePk)
      expect(hexEncode(sig)).toBe(v.sig)
      const pk = key.publicKey
      const ok = await verifyNoiseBinding(pk, noisePk, hexDecode(v.sig))
      expect(ok).toBe(true)
    }
  })

  it("pairingLink", () => {
    for (const v of V.pairingLink) {
      const parsed = parsePairingLink(v.link)
      expect(parsed.payload).toEqual(v.payload)
      expect(buildPairingLink(parsed.shellOrigin, v.payload)).toBe(v.link)
    }
  })

  it("jws", async () => {
    for (const v of V.jws) {
      const result = await verifyRelayToken(v.token, v.jwks, v.issuer, v.now)
      expect(result.ok).toBe(v.valid)
      if (result.ok) {
        expect(result.claims).toEqual(v.claims)
      } else {
        expect(result.error).toBe(v.error)
      }
    }
  })

  it("noise", async () => {
    for (const v of V.noise) {
      const prologue = hexDecode(v.prologue)
      const psk = v.psk === null ? null : hexDecode(v.psk)
      const initStatic = await x25519FromPrivate(hexDecode(v.initStaticPriv))
      const respStatic = await x25519FromPrivate(hexDecode(v.respStaticPriv))
      const initiator = await NoiseInitiator.create({
        pattern: v.pattern,
        prologue,
        staticKey: initStatic,
        remoteStatic: respStatic.publicKey,
        psk,
        ephemeral: hexDecode(v.initEphemeralPriv),
      })
      const responder = await NoiseResponder.create({
        pattern: v.pattern,
        prologue,
        staticKey: hexDecode(v.respStaticPriv),
        psk,
        ephemeral: hexDecode(v.respEphemeralPriv),
      })

      const msg1 = await initiator.writeMessage1(hexDecode(v.msg1Payload))
      expect(hexEncode(msg1)).toBe(v.msg1)
      const read1 = await responder.readMessage1(msg1)
      expect(hexEncode(read1.payload)).toBe(v.msg1Payload)
      expect(read1.remoteStatic).toEqual(initStatic.publicKey)

      const resp = await responder.writeMessage2(hexDecode(v.msg2Payload))
      expect(hexEncode(resp.message)).toBe(v.msg2)
      const init = await initiator.readMessage2(resp.message)
      expect(hexEncode(init.payload)).toBe(v.msg2Payload)
      // A whole msg2: its identity signs the Noise key the handshake ran with.
      const msg2 = parseMsg2(new TextDecoder().decode(init.payload))
      expect(
        await verifyNoiseBinding(
          b64uDecode(msg2.hostPk),
          respStatic.publicKey,
          b64uDecode(msg2.noiseSig)
        )
      ).toBe(true)
      expect(hexEncode(init.handshakeHash)).toBe(v.handshakeHash)
      expect(hexEncode(resp.handshakeHash)).toBe(v.handshakeHash)

      for (const t of v.transport) {
        const forward = t.dir === "i2r"
        const sender = forward ? init.transport : resp.transport
        const receiver = forward ? resp.transport : init.transport
        if (t.rekeyBefore) {
          await sender.rekeyOutgoing()
          await receiver.rekeyIncoming()
        }
        const ciphertext = await sender.encrypt(hexDecode(t.plaintext))
        expect(hexEncode(ciphertext)).toBe(t.ciphertext)
        const plaintext = await receiver.decrypt(ciphertext)
        expect(hexEncode(plaintext)).toBe(t.plaintext)
      }
    }
  })
})
