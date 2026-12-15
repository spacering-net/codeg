// @vitest-environment node

import { describe, expect, it } from "vitest"

import { utf8Decode, utf8Encode } from "./bytes.ts"
import { ProtoError } from "./errors.ts"
import {
  generateX25519,
  x25519FromPrivate,
  type X25519KeyPair,
} from "./keys.ts"
import {
  NoiseInitiator,
  noisePrologue,
  NoiseResponder,
  type NoisePattern,
  type NoiseTransport,
} from "./noise.ts"

const HOST_ID = "fvyrmqvxe2yeialcpsu7xlbs6u"
const PROLOGUE = noisePrologue(HOST_ID, "uLw_sXQLXL_ccFW4K3VcVQ")
const PSK = new Uint8Array(32).fill(0x5a)

/** The `ProtoError` code a promise rejects with. */
async function failureCode(promise: Promise<unknown>): Promise<string> {
  try {
    await promise
  } catch (e) {
    return e instanceof ProtoError ? e.code : `not a ProtoError: ${e}`
  }
  return "resolved"
}

function pskFor(pattern: NoisePattern): Uint8Array | null {
  return pattern === "IKpsk1" ? PSK : null
}

interface Session {
  device: NoiseTransport
  host: NoiseTransport
  deviceStatic: X25519KeyPair
  msg1Payload: string
  msg2Payload: string
  remoteStatic: Uint8Array
  hashes: [Uint8Array, Uint8Array]
}

async function handshake(pattern: NoisePattern): Promise<Session> {
  const deviceStatic = await generateX25519()
  const hostStatic = await generateX25519()
  const initiator = await NoiseInitiator.create({
    pattern,
    prologue: PROLOGUE,
    staticKey: deviceStatic,
    remoteStatic: hostStatic.publicKey,
    psk: pskFor(pattern),
  })
  const responder = await NoiseResponder.create({
    pattern,
    prologue: PROLOGUE,
    staticKey: hostStatic,
    psk: pskFor(pattern),
  })
  const msg1 = await initiator.writeMessage1(utf8Encode(`{"proto":[1]}`))
  const read1 = await responder.readMessage1(msg1)
  const written2 = await responder.writeMessage2(utf8Encode(`{"proto":1}`))
  const read2 = await initiator.readMessage2(written2.message)
  return {
    device: read2.transport,
    host: written2.transport,
    deviceStatic,
    msg1Payload: utf8Decode(read1.payload),
    msg2Payload: utf8Decode(read2.payload),
    remoteStatic: read1.remoteStatic,
    hashes: [read2.handshakeHash, written2.handshakeHash],
  }
}

async function roundTrip(
  from: NoiseTransport,
  to: NoiseTransport,
  text: string
): Promise<string> {
  const ciphertext = await from.encrypt(utf8Encode(text))
  return utf8Decode(await to.decrypt(ciphertext))
}

describe.each(["IKpsk1", "IK"] as const)("Noise %s", (pattern) => {
  it("completes the handshake and exchanges payloads", async () => {
    const s = await handshake(pattern)
    expect(s.msg1Payload).toBe(`{"proto":[1]}`)
    expect(s.msg2Payload).toBe(`{"proto":1}`)
    expect(s.remoteStatic).toEqual(s.deviceStatic.publicKey)
    expect(s.hashes[0]).toEqual(s.hashes[1])
    expect(s.hashes[0]).toHaveLength(32)
  })

  it("carries transport messages both ways, across rekeys", async () => {
    const s = await handshake(pattern)
    for (let round = 0; round < 3; round++) {
      expect(await roundTrip(s.device, s.host, `d${round}`)).toBe(`d${round}`)
      expect(await roundTrip(s.host, s.device, `h${round}`)).toBe(`h${round}`)
      await s.device.rekeyOutgoing()
      await s.host.rekeyIncoming()
      expect(await roundTrip(s.device, s.host, "after")).toBe("after")
      await s.host.rekeyOutgoing()
      await s.device.rekeyIncoming()
      expect(await roundTrip(s.host, s.device, "after")).toBe("after")
    }
  })

  it("fails when only one side rekeys", async () => {
    const s = await handshake(pattern)
    await s.device.rekeyOutgoing()
    const ciphertext = await s.device.encrypt(utf8Encode("x"))
    const code = await failureCode(s.host.decrypt(ciphertext))
    expect(code).toBe("decrypt_failed")
  })

  it("keeps call order for pipelined encrypts", async () => {
    const s = await handshake(pattern)
    const pending = [0, 1, 2, 3, 4].map((i) =>
      s.device.encrypt(utf8Encode(`m${i}`))
    )
    const rekeyed = s.device.rekeyOutgoing()
    const last = s.device.encrypt(utf8Encode("m5"))
    const ciphertexts = await Promise.all([...pending, last])
    await rekeyed
    const out: string[] = []
    for (let i = 0; i < ciphertexts.length; i++) {
      if (i === 5) await s.host.rekeyIncoming()
      out.push(utf8Decode(await s.host.decrypt(ciphertexts[i])))
    }
    expect(out).toEqual(["m0", "m1", "m2", "m3", "m4", "m5"])
  })

  it("does not advance the nonce on a failed decrypt", async () => {
    const s = await handshake(pattern)
    const ciphertext = await s.device.encrypt(utf8Encode("ok"))
    const tampered = ciphertext.slice()
    tampered[0] ^= 1
    expect(await failureCode(s.host.decrypt(tampered))).toBe("decrypt_failed")
    expect(utf8Decode(await s.host.decrypt(ciphertext))).toBe("ok")
  })

  it("enforces the 65535-byte message limit", async () => {
    const s = await handshake(pattern)
    const max = await s.device.encrypt(new Uint8Array(65519))
    expect(max).toHaveLength(65535)
    expect(await s.host.decrypt(max)).toHaveLength(65519)
    const tooBig = s.device.encrypt(new Uint8Array(65520))
    expect(await failureCode(tooBig)).toBe("too_large")
    const tooLong = s.host.decrypt(new Uint8Array(65536))
    expect(await failureCode(tooLong)).toBe("too_large")
  })

  it("rejects a different prologue", async () => {
    const hostStatic = await generateX25519()
    const initiator = await NoiseInitiator.create({
      pattern,
      prologue: PROLOGUE,
      staticKey: await generateX25519(),
      remoteStatic: hostStatic.publicKey,
      psk: pskFor(pattern),
    })
    const responder = await NoiseResponder.create({
      pattern,
      prologue: noisePrologue(HOST_ID, "other"),
      staticKey: hostStatic,
      psk: pskFor(pattern),
    })
    const msg1 = await initiator.writeMessage1(new Uint8Array(0))
    const code = await failureCode(responder.readMessage1(msg1))
    expect(code).toBe("decrypt_failed")
  })

  it("rejects a message 1 meant for another host key", async () => {
    const initiator = await NoiseInitiator.create({
      pattern,
      prologue: PROLOGUE,
      staticKey: await generateX25519(),
      remoteStatic: (await generateX25519()).publicKey,
      psk: pskFor(pattern),
    })
    const responder = await NoiseResponder.create({
      pattern,
      prologue: PROLOGUE,
      staticKey: await generateX25519(),
      psk: pskFor(pattern),
    })
    const msg1 = await initiator.writeMessage1(new Uint8Array(0))
    const code = await failureCode(responder.readMessage1(msg1))
    expect(code).toBe("decrypt_failed")
  })

  it("rejects a tampered message 2", async () => {
    const hostStatic = await generateX25519()
    const initiator = await NoiseInitiator.create({
      pattern,
      prologue: PROLOGUE,
      staticKey: await generateX25519(),
      remoteStatic: hostStatic.publicKey,
      psk: pskFor(pattern),
    })
    const responder = await NoiseResponder.create({
      pattern,
      prologue: PROLOGUE,
      staticKey: hostStatic,
      psk: pskFor(pattern),
    })
    await responder.readMessage1(await initiator.writeMessage1(utf8Encode("")))
    const { message } = await responder.writeMessage2(utf8Encode("{}"))
    message[message.length - 1] ^= 0x80
    const code = await failureCode(initiator.readMessage2(message))
    expect(code).toBe("decrypt_failed")
  })

  it("enforces the call order", async () => {
    const hostStatic = await generateX25519()
    const initiator = await NoiseInitiator.create({
      pattern,
      prologue: PROLOGUE,
      staticKey: await generateX25519(),
      remoteStatic: hostStatic.publicKey,
      psk: pskFor(pattern),
    })
    const early = initiator.readMessage2(new Uint8Array(48))
    expect(await failureCode(early)).toBe("handshake_state")
    await initiator.writeMessage1(new Uint8Array(0))
    const again = initiator.writeMessage1(new Uint8Array(0))
    expect(await failureCode(again)).toBe("handshake_state")
  })
})

describe("Noise PSK and key inputs", () => {
  it("rejects a wrong PSK", async () => {
    const hostStatic = await generateX25519()
    const initiator = await NoiseInitiator.create({
      pattern: "IKpsk1",
      prologue: PROLOGUE,
      staticKey: await generateX25519(),
      remoteStatic: hostStatic.publicKey,
      psk: new Uint8Array(32).fill(1),
    })
    const responder = await NoiseResponder.create({
      pattern: "IKpsk1",
      prologue: PROLOGUE,
      staticKey: hostStatic,
      psk: new Uint8Array(32).fill(2),
    })
    const msg1 = await initiator.writeMessage1(utf8Encode("{}"))
    const code = await failureCode(responder.readMessage1(msg1))
    expect(code).toBe("decrypt_failed")
  })

  it("requires a PSK exactly for IKpsk1", async () => {
    const hostStatic = await generateX25519()
    const base = {
      prologue: PROLOGUE,
      staticKey: hostStatic,
      remoteStatic: hostStatic.publicKey,
    }
    const missing = NoiseInitiator.create({ ...base, pattern: "IKpsk1" })
    expect(await failureCode(missing)).toBe("bad_key")
    const extra = NoiseInitiator.create({ ...base, pattern: "IK", psk: PSK })
    expect(await failureCode(extra)).toBe("bad_key")
    const short = NoiseResponder.create({
      pattern: "IKpsk1",
      prologue: PROLOGUE,
      staticKey: hostStatic,
      psk: new Uint8Array(16),
    })
    expect(await failureCode(short)).toBe("bad_key")
  })

  it("is deterministic with raw keys and fixed ephemerals", async () => {
    const raw = (n: number) => new Uint8Array(32).fill(n)
    const hostPublic = (await x25519FromPrivate(raw(3))).publicKey
    const run = async () => {
      const host = await NoiseResponder.create({
        pattern: "IKpsk1",
        prologue: PROLOGUE,
        staticKey: raw(3),
        psk: PSK,
        ephemeral: raw(4),
      })
      const device = await NoiseInitiator.create({
        pattern: "IKpsk1",
        prologue: PROLOGUE,
        staticKey: raw(1),
        remoteStatic: hostPublic,
        psk: PSK,
        ephemeral: raw(2),
      })
      const msg1 = await device.writeMessage1(utf8Encode("a"))
      await host.readMessage1(msg1)
      const { message } = await host.writeMessage2(utf8Encode("b"))
      const done = await device.readMessage2(message)
      return { msg1, message, hash: done.handshakeHash }
    }
    const first = await run()
    const second = await run()
    expect(second.msg1).toEqual(first.msg1)
    expect(second.message).toEqual(first.message)
    expect(second.hash).toEqual(first.hash)
    // 32 (e) + 48 (encrypted s) + 1 + 16 (payload) bytes.
    expect(first.msg1).toHaveLength(97)
    expect(first.message).toHaveLength(32 + 1 + 16)
  })
})
