// @vitest-environment node

import { describe, expect, it } from "vitest"

import { concatBytes, utf8Decode, utf8Encode } from "./bytes.ts"
import { ProtoError } from "./errors.ts"
import { generateEd25519 } from "./keys.ts"
import {
  noiseBindingMessage,
  popMessage,
  registerMessage,
  signNoiseBinding,
  signPop,
  signRegister,
  verifyNoiseBinding,
  verifyPop,
  verifyRegister,
} from "./pop.ts"

const ORIGIN = "https://relay.example.com"
const NONCE = new Uint8Array(32).map((_, i) => 255 - i)

describe("proof of possession", () => {
  it("builds the login message bytes", () => {
    const prefix = utf8Encode("codeg-relay/1\nhttps://relay.example.com\n")
    expect(popMessage(ORIGIN, NONCE)).toEqual(concatBytes(prefix, NONCE))
    expect(() => popMessage(ORIGIN, new Uint8Array(31))).toThrow(ProtoError)
  })

  it("builds the registration message bytes", () => {
    const hostId = "fvyrmqvxe2yeialcpsu7xlbs6u"
    const msg = registerMessage("1234", hostId, 1700000000)
    const expected = `codeg-relay/register\n1234\n${hostId}\n1700000000`
    expect(utf8Decode(msg)).toBe(expected)
    const numeric = registerMessage(1234, "h", 5)
    expect(numeric).toEqual(registerMessage("1234", "h", 5))
  })

  it("signs and verifies both messages", async () => {
    const key = await generateEd25519()
    const sig = await signPop(key.privateKey, ORIGIN, NONCE)
    expect(await verifyPop(key.publicKey, ORIGIN, NONCE, sig)).toBe(true)
    const other = "https://relay.example.com:8443"
    expect(await verifyPop(key.publicKey, other, NONCE, sig)).toBe(false)

    const reg = await signRegister(key.privateKey, "1234", "h", 1)
    expect(await verifyRegister(key.publicKey, "1234", "h", 1, reg)).toBe(true)
    expect(await verifyRegister(key.publicKey, "1234", "h", 2, reg)).toBe(false)
  })

  it("binds a Noise key to the identity", async () => {
    const noisePk = new Uint8Array(32).map((_, i) => i)
    const prefix = utf8Encode("codeg-relay/noise\n")
    expect(noiseBindingMessage(noisePk)).toEqual(concatBytes(prefix, noisePk))
    expect(() => noiseBindingMessage(new Uint8Array(31))).toThrow(ProtoError)

    const key = await generateEd25519()
    const sig = await signNoiseBinding(key.privateKey, noisePk)
    expect(await verifyNoiseBinding(key.publicKey, noisePk, sig)).toBe(true)
    const otherNoise = new Uint8Array(32).fill(7)
    expect(await verifyNoiseBinding(key.publicKey, otherNoise, sig)).toBe(false)
    const other = await generateEd25519()
    expect(await verifyNoiseBinding(other.publicKey, noisePk, sig)).toBe(false)
    const tampered = sig.slice()
    tampered[0] ^= 1
    expect(await verifyNoiseBinding(key.publicKey, noisePk, tampered)).toBe(
      false
    )
    // Wrong lengths are a failed check, not an exception.
    const short = new Uint8Array(31)
    expect(await verifyNoiseBinding(key.publicKey, short, sig)).toBe(false)
    expect(await verifyNoiseBinding(short, noisePk, sig)).toBe(false)
    expect(
      await verifyNoiseBinding(key.publicKey, noisePk, sig.slice(0, 63))
    ).toBe(false)
  })
})
