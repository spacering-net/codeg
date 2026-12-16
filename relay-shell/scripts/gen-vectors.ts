/**
 * Expands relay-shell/test-vectors/inputs.json into vectors.json, the shared
 * test vectors both protocol implementations (TypeScript and Rust) recompute
 * and compare. Runs on plain Node 24 (type stripping, WebCrypto):
 *
 *   node relay-shell/scripts/gen-vectors.ts
 *
 * Every `expect*` value in the inputs is asserted, so a wrong implementation
 * fails here instead of producing wrong vectors.
 */
import { readFileSync, writeFileSync } from "node:fs"
import { dirname, join } from "node:path"
import { fileURLToPath } from "node:url"

import {
  b64uDecode,
  b64uEncode,
  buildPairingLink,
  bytesEqual,
  ctrlFrame,
  ed25519FromSeed,
  ed25519Jwk,
  encodeFrame,
  hexDecode,
  hexEncode,
  hkdf,
  hostIdFromPk,
  NoiseInitiator,
  noisePrologue,
  NoiseResponder,
  normalizeOrigin,
  pairingPsk,
  parseMsg1Pair,
  parseMsg1Resume,
  parseMsg2,
  parsePairingLink,
  sasCode,
  serializeMsg2,
  sha256,
  signJws,
  signNoiseBinding,
  signPop,
  signRegister,
  utf8Encode,
  verifyNoiseBinding,
  verifyPop,
  verifyRelayToken,
  x25519FromPrivate,
  type CtrlMessage,
  type Ed25519KeyPair,
  type Frame,
  type JsonObject,
  type Jwks,
  type LinkRelay,
  type Msg2,
  type NoisePattern,
  type OpCode,
  type PairingLinkPayload,
} from "../src/proto/index.ts"

interface Inputs {
  hostId: {
    ed25519Seed?: string
    ed25519Pk?: string
    expectEd25519Pk?: string
  }[]
  hkdf: { ikm: string; info: string; len: number; expectOkm?: string }[]
  sas: { handshakeHashes: string[]; findLeadingZeros: number }
  origin: { valid: { input: string; expect: string }[]; invalid: string[] }
  frame: {
    op: number
    flags: number
    stream: number
    payloadText?: string
    payloadHex?: string
    payloadRule?: { len: number }
    expectLength: number
  }[]
  pop: { ed25519Seed: string; origin: string; nonce: string }[]
  register: { ed25519Seed: string; srn: string; ts: number }[]
  noiseBinding: { ed25519Seed: string; hostNoiseStaticPriv: string }[]
  pairingLink: {
    shellOrigin: string
    hostEd25519Seed: string
    hostNoiseStaticPriv: string
    s: string
    relays: LinkRelay[]
    name: string
    exp: number
  }[]
  jws: {
    issuer: string
    keys: { kid: string; seed: string }[]
    baseHeader: JsonObject
    baseClaims: JsonObject
    cases: {
      name: string
      header?: JsonObject
      claims?: JsonObject
      signWith?: string
      tamper?: "signature" | "claims"
      unsigned?: boolean
      now: number
      expect: string | null
    }[]
  }
  noise: {
    pattern: NoisePattern
    prologue: { hostId: string; connId: string }
    /** The Host identity; msg2 carries its public key and `noiseSig`. */
    hostEd25519Seed: string
    pairingSecret: string | null
    initStaticPriv: string
    initEphemeralPriv: string
    respStaticPriv: string
    respEphemeralPriv: string
    msg1Payload: unknown
    /** msg2 without `hostPk` and `noiseSig`, which are derived. */
    msg2Payload: Omit<Msg2, "hostPk" | "noiseSig">
    transport: {
      dir: "i2r" | "r2i"
      rekeyBefore: boolean
      hex?: string
      text?: string
      ctrl?: CtrlMessage
    }[]
  }[]
}

function check(cond: boolean, what: string): asserts cond {
  if (!cond) throw new Error(`vector generation failed: ${what}`)
}

/** `payloadRule {len}`: byte[i] = i % 251. */
function expandPayloadRule(len: number): Uint8Array {
  const out = new Uint8Array(len)
  for (let i = 0; i < len; i++) out[i] = i % 251
  return out
}

async function genHostId(inputs: Inputs) {
  const out = []
  for (const c of inputs.hostId) {
    let pk: Uint8Array
    if (c.ed25519Seed !== undefined) {
      pk = (await ed25519FromSeed(hexDecode(c.ed25519Seed))).publicKey
      if (c.expectEd25519Pk !== undefined) {
        check(hexEncode(pk) === c.expectEd25519Pk, "Ed25519 public key")
      }
    } else {
      check(c.ed25519Pk !== undefined, "hostId input")
      pk = hexDecode(c.ed25519Pk)
    }
    const hostId = await hostIdFromPk(pk)
    check(hostId.length === 26, "hostId length")
    out.push({ ed25519Pk: hexEncode(pk), hostId })
  }
  return out
}

async function genHkdf(inputs: Inputs) {
  const out = []
  for (const c of inputs.hkdf) {
    const okm = hexEncode(await hkdf(hexDecode(c.ikm), c.info, c.len))
    if (c.expectOkm !== undefined) check(okm === c.expectOkm, "HKDF RFC case")
    out.push({ ikm: c.ikm, info: c.info, len: c.len, okm })
  }
  return out
}

async function genSas(inputs: Inputs) {
  const out = []
  for (const h of inputs.sas.handshakeHashes) {
    out.push({ handshakeHash: h, sas: await sasCode(hexDecode(h)) })
  }
  const zeros = "0".repeat(inputs.sas.findLeadingZeros)
  for (let i = 0; ; i++) {
    const h = await sha256(utf8Encode(`sas-${i}`))
    const sas = await sasCode(h)
    if (sas.startsWith(zeros)) {
      out.push({ handshakeHash: hexEncode(h), sas })
      break
    }
  }
  for (const v of out) check(/^[0-9]{6}$/.test(v.sas), "SAS format")
  return out
}

function genOrigin(inputs: Inputs) {
  const valid = inputs.origin.valid.map((c) => {
    const normalized = normalizeOrigin(c.input)
    check(normalized === c.expect, `origin ${c.input} → ${normalized}`)
    return { input: c.input, normalized }
  })
  for (const input of inputs.origin.invalid) {
    let rejected = false
    try {
      normalizeOrigin(input)
    } catch {
      rejected = true
    }
    check(rejected, `origin ${JSON.stringify(input)} must be rejected`)
  }
  return { valid, invalid: inputs.origin.invalid }
}

function genFrame(inputs: Inputs) {
  return inputs.frame.map((c) => {
    let payload: Uint8Array
    if (c.payloadRule !== undefined) {
      payload = expandPayloadRule(c.payloadRule.len)
    } else if (c.payloadText !== undefined) {
      payload = utf8Encode(c.payloadText)
    } else {
      payload = hexDecode(c.payloadHex ?? "")
    }
    const frame: Frame = {
      op: c.op as OpCode,
      flags: c.flags,
      stream: c.stream,
      payload,
    }
    const encoded = encodeFrame(frame)
    check(encoded.length === c.expectLength, `frame length ${encoded.length}`)
    return {
      op: c.op,
      flags: c.flags,
      stream: c.stream,
      payload: hexEncode(payload),
      encoded: hexEncode(encoded),
    }
  })
}

async function genPop(inputs: Inputs) {
  const out = []
  for (const c of inputs.pop) {
    const key = await ed25519FromSeed(hexDecode(c.ed25519Seed))
    const nonce = hexDecode(c.nonce)
    const sig = await signPop(key.privateKey, c.origin, nonce)
    check(await verifyPop(key.publicKey, c.origin, nonce, sig), "PoP verify")
    out.push({
      ed25519Seed: c.ed25519Seed,
      origin: c.origin,
      nonce: c.nonce,
      sig: hexEncode(sig),
    })
  }
  return out
}

async function genRegister(inputs: Inputs) {
  const out = []
  for (const c of inputs.register) {
    const key = await ed25519FromSeed(hexDecode(c.ed25519Seed))
    const hostId = await hostIdFromPk(key.publicKey)
    const sig = await signRegister(key.privateKey, c.srn, hostId, c.ts)
    out.push({
      ed25519Seed: c.ed25519Seed,
      srn: c.srn,
      hostId,
      ts: c.ts,
      sig: hexEncode(sig),
    })
  }
  return out
}

/** msg2 `noiseSig`: the Host identity signs its Noise static key. */
async function genNoiseBinding(inputs: Inputs) {
  const out = []
  for (const c of inputs.noiseBinding) {
    const key = await ed25519FromSeed(hexDecode(c.ed25519Seed))
    const noise = await x25519FromPrivate(hexDecode(c.hostNoiseStaticPriv))
    const sig = await signNoiseBinding(key.privateKey, noise.publicKey)
    check(
      await verifyNoiseBinding(key.publicKey, noise.publicKey, sig),
      "noise binding verify"
    )
    out.push({
      ed25519Seed: c.ed25519Seed,
      hostNoisePk: hexEncode(noise.publicKey),
      sig: hexEncode(sig),
    })
  }
  return out
}

async function genPairingLink(inputs: Inputs) {
  const out = []
  for (const c of inputs.pairingLink) {
    const host = await ed25519FromSeed(hexDecode(c.hostEd25519Seed))
    const noise = await x25519FromPrivate(hexDecode(c.hostNoiseStaticPriv))
    const payload: PairingLinkPayload = {
      v: 1,
      hostId: await hostIdFromPk(host.publicKey),
      hostNoisePk: b64uEncode(noise.publicKey),
      s: b64uEncode(hexDecode(c.s)),
      relays: c.relays,
      name: c.name,
      exp: c.exp,
    }
    const link = buildPairingLink(c.shellOrigin, payload)
    const parsed = parsePairingLink(link)
    check(parsed.shellOrigin === c.shellOrigin, "pairing link origin")
    check(
      JSON.stringify(parsed.payload) === JSON.stringify(payload),
      "pairing link round trip"
    )
    out.push({ link, payload })
  }
  return out
}

async function genJws(inputs: Inputs) {
  const { issuer } = inputs.jws
  const keys = new Map<string, Ed25519KeyPair>()
  const jwks: Jwks = { keys: [] }
  for (const k of inputs.jws.keys) {
    const pair = await ed25519FromSeed(hexDecode(k.seed))
    keys.set(k.kid, pair)
    jwks.keys.push(ed25519Jwk(k.kid, pair.publicKey))
  }
  const out = []
  for (const c of inputs.jws.cases) {
    const header: JsonObject = { ...inputs.jws.baseHeader, ...c.header }
    const claims: JsonObject = { ...inputs.jws.baseClaims, ...c.claims }
    const signer = keys.get(c.signWith ?? String(header.kid))
    check(signer !== undefined, `JWS case ${c.name}: signing key`)
    let token = await signJws(header, claims, signer.privateKey)
    const [h, p, s] = token.split(".")
    if (c.unsigned) {
      token = `${h}.${p}.`
    } else if (c.tamper === "signature") {
      const sig = b64uDecode(s)
      sig[0] ^= 0x01
      token = `${h}.${p}.${b64uEncode(sig)}`
    } else if (c.tamper === "claims") {
      const forged = { ...claims, sub: "9999" }
      token = `${h}.${b64uEncode(utf8Encode(JSON.stringify(forged)))}.${s}`
    }
    const result = await verifyRelayToken(token, jwks, issuer, c.now)
    const error = result.ok ? null : result.error
    check(error === c.expect, `JWS case ${c.name}: got ${error}`)
    out.push({
      jwks,
      token,
      now: c.now,
      issuer,
      valid: result.ok,
      claims: result.ok ? claims : null,
      error,
    })
  }
  return out
}

function payloadBytes(value: unknown): Uint8Array {
  return utf8Encode(typeof value === "string" ? value : JSON.stringify(value))
}

async function genNoise(inputs: Inputs) {
  const out = []
  for (const c of inputs.noise) {
    const prologue = noisePrologue(c.prologue.hostId, c.prologue.connId)
    let psk: Uint8Array | null = null
    if (c.pairingSecret !== null) {
      psk = await pairingPsk(hexDecode(c.pairingSecret))
    }
    const initStatic = await x25519FromPrivate(hexDecode(c.initStaticPriv))
    const respStatic = await x25519FromPrivate(hexDecode(c.respStaticPriv))
    const initiator = await NoiseInitiator.create({
      pattern: c.pattern,
      prologue,
      staticKey: initStatic,
      remoteStatic: respStatic.publicKey,
      psk,
      ephemeral: hexDecode(c.initEphemeralPriv),
    })
    const responder = await NoiseResponder.create({
      pattern: c.pattern,
      prologue,
      staticKey: respStatic,
      psk,
      ephemeral: hexDecode(c.respEphemeralPriv),
    })
    const host = await ed25519FromSeed(hexDecode(c.hostEd25519Seed))
    check(
      (await hostIdFromPk(host.publicKey)) === c.prologue.hostId,
      "prologue host id is the Host identity's"
    )
    const msg1Payload = payloadBytes(c.msg1Payload)
    const msg1Text = JSON.stringify(c.msg1Payload)
    if (c.pattern === "IKpsk1") parseMsg1Pair(msg1Text)
    else parseMsg1Resume(msg1Text)
    const msg2Text = serializeMsg2({
      ...c.msg2Payload,
      hostPk: b64uEncode(host.publicKey),
      noiseSig: b64uEncode(
        await signNoiseBinding(host.privateKey, respStatic.publicKey)
      ),
    })
    const msg2 = parseMsg2(msg2Text)
    check(
      await verifyNoiseBinding(
        b64uDecode(msg2.hostPk),
        respStatic.publicKey,
        b64uDecode(msg2.noiseSig)
      ),
      "msg2 noiseSig"
    )
    const msg2Payload = utf8Encode(msg2Text)
    const msg1 = await initiator.writeMessage1(msg1Payload)
    const read1 = await responder.readMessage1(msg1)
    check(bytesEqual(read1.payload, msg1Payload), "msg1 payload")
    check(
      bytesEqual(read1.remoteStatic, initStatic.publicKey),
      "initiator static key"
    )
    const resp = await responder.writeMessage2(msg2Payload)
    const init = await initiator.readMessage2(resp.message)
    check(bytesEqual(init.payload, msg2Payload), "msg2 payload")
    check(
      bytesEqual(init.handshakeHash, resp.handshakeHash),
      "handshake hash agreement"
    )

    const transport = []
    for (const t of c.transport) {
      const forward = t.dir === "i2r"
      const sender = forward ? init.transport : resp.transport
      const receiver = forward ? resp.transport : init.transport
      if (t.rekeyBefore) {
        await sender.rekeyOutgoing()
        await receiver.rekeyIncoming()
      }
      let plaintext: Uint8Array
      if (t.ctrl !== undefined) {
        plaintext = encodeFrame(ctrlFrame(t.ctrl))
      } else if (t.text !== undefined) {
        plaintext = utf8Encode(t.text)
      } else {
        plaintext = hexDecode(t.hex ?? "")
      }
      const ciphertext = await sender.encrypt(plaintext)
      const decrypted = await receiver.decrypt(ciphertext)
      check(bytesEqual(decrypted, plaintext), "transport round trip")
      transport.push({
        dir: t.dir,
        rekeyBefore: t.rekeyBefore,
        plaintext: hexEncode(plaintext),
        ciphertext: hexEncode(ciphertext),
      })
    }

    out.push({
      pattern: c.pattern,
      prologue: hexEncode(prologue),
      psk: psk === null ? null : hexEncode(psk),
      initStaticPriv: c.initStaticPriv,
      initEphemeralPriv: c.initEphemeralPriv,
      respStaticPriv: c.respStaticPriv,
      respEphemeralPriv: c.respEphemeralPriv,
      msg1Payload: hexEncode(msg1Payload),
      msg2Payload: hexEncode(msg2Payload),
      msg1: hexEncode(msg1),
      msg2: hexEncode(resp.message),
      handshakeHash: hexEncode(init.handshakeHash),
      transport,
    })
  }
  return out
}

async function main(): Promise<void> {
  const dir = join(dirname(fileURLToPath(import.meta.url)), "../test-vectors")
  const text = readFileSync(join(dir, "inputs.json"), "utf8")
  const inputs = JSON.parse(text) as Inputs
  const origin = genOrigin(inputs)
  const vectors = {
    version: 1,
    hostId: await genHostId(inputs),
    hkdf: await genHkdf(inputs),
    sas: await genSas(inputs),
    origin: origin.valid,
    // Not in the base format: inputs every implementation must reject.
    originInvalid: origin.invalid,
    frame: genFrame(inputs),
    pop: await genPop(inputs),
    register: await genRegister(inputs),
    noiseBinding: await genNoiseBinding(inputs),
    pairingLink: await genPairingLink(inputs),
    jws: await genJws(inputs),
    noise: await genNoise(inputs),
  }
  const outPath = join(dir, "vectors.json")
  writeFileSync(outPath, `${JSON.stringify(vectors, null, 2)}\n`)
  console.log(`wrote ${outPath}`)
}

await main()
