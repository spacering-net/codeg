// @vitest-environment node

import { describe, expect, it } from "vitest"

import { hexDecode, hexEncode, utf8Encode } from "./bytes.ts"
import {
  ed25519FromSeed,
  ed25519Sign,
  ed25519Verify,
  exportRawPrivate,
  generateEd25519,
  generateX25519,
  x25519,
  x25519FromPrivate,
} from "./keys.ts"

// RFC 7748 §6.1
const ALICE_PRIV =
  "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a"
const ALICE_PUB =
  "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"
const BOB_PRIV =
  "5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb"
const BOB_PUB =
  "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f"
const SHARED =
  "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742"

// RFC 8032 §7.1, TEST 1
const ED_SEED =
  "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60"
const ED_PK = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
const ED_SIG_EMPTY =
  "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"

describe("X25519", () => {
  it("matches RFC 7748 with non-extractable keys", async () => {
    const alice = await x25519FromPrivate(hexDecode(ALICE_PRIV))
    const bob = await x25519FromPrivate(hexDecode(BOB_PRIV))
    expect(alice.privateKey.extractable).toBe(false)
    expect(hexEncode(alice.publicKey)).toBe(ALICE_PUB)
    expect(hexEncode(bob.publicKey)).toBe(BOB_PUB)
    const ab = await x25519(alice.privateKey, bob.publicKey)
    const ba = await x25519(bob.privateKey, alice.publicKey)
    expect(hexEncode(ab)).toBe(SHARED)
    expect(hexEncode(ba)).toBe(SHARED)
  })

  it("generates working pairs and exports extractable ones", async () => {
    const a = await generateX25519()
    const b = await generateX25519(true)
    expect(a.publicKey).toHaveLength(32)
    const ab = await x25519(a.privateKey, b.publicKey)
    expect(await x25519(b.privateKey, a.publicKey)).toEqual(ab)
    const raw = await exportRawPrivate(b.privateKey)
    expect((await x25519FromPrivate(raw)).publicKey).toEqual(b.publicKey)
  })
})

describe("Ed25519", () => {
  it("matches RFC 8032 test 1", async () => {
    const key = await ed25519FromSeed(hexDecode(ED_SEED))
    expect(key.privateKey.extractable).toBe(false)
    expect(hexEncode(key.publicKey)).toBe(ED_PK)
    const sig = await ed25519Sign(key.privateKey, new Uint8Array(0))
    expect(hexEncode(sig)).toBe(ED_SIG_EMPTY)
    const ok = await ed25519Verify(key.publicKey, new Uint8Array(0), sig)
    expect(ok).toBe(true)
  })

  it("rejects wrong messages, keys and malformed input", async () => {
    const a = await generateEd25519()
    const b = await generateEd25519()
    const msg = utf8Encode("codeg")
    const sig = await ed25519Sign(a.privateKey, msg)
    expect(await ed25519Verify(a.publicKey, msg, sig)).toBe(true)
    expect(await ed25519Verify(b.publicKey, msg, sig)).toBe(false)
    expect(await ed25519Verify(a.publicKey, utf8Encode("x"), sig)).toBe(false)
    expect(await ed25519Verify(a.publicKey, msg, sig.subarray(1))).toBe(false)
    expect(await ed25519Verify(new Uint8Array(31), msg, sig)).toBe(false)
  })
})
