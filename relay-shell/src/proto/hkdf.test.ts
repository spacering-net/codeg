// @vitest-environment node

import { describe, expect, it } from "vitest"

import { concatBytes, hexDecode, hexEncode, utf8Encode } from "./bytes.ts"
import { hkdf, hmacSha256, noiseHkdf } from "./hkdf.ts"

describe("hmacSha256", () => {
  it("matches RFC 4231 test case 2", async () => {
    const mac = await hmacSha256(
      utf8Encode("Jefe"),
      utf8Encode("what do ya want for nothing?")
    )
    expect(hexEncode(mac)).toBe(
      "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    )
  })

  it("treats an empty key like 32 zero bytes", async () => {
    const data = utf8Encode("x")
    expect(await hmacSha256(new Uint8Array(0), data)).toEqual(
      await hmacSha256(new Uint8Array(32), data)
    )
  })
})

describe("hkdf", () => {
  it("matches RFC 5869 test case 3 (empty salt and info)", async () => {
    const okm = await hkdf(new Uint8Array(22).fill(0x0b), "", 42)
    expect(hexEncode(okm)).toBe(
      "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8"
    )
  })

  it("is a prefix-consistent stream", async () => {
    const ikm = new Uint8Array(32).fill(9)
    const long = await hkdf(ikm, "codeg-relay/gate", 100)
    const short = await hkdf(ikm, "codeg-relay/gate", 32)
    expect(long.subarray(0, 32)).toEqual(short)
    expect(await hkdf(ikm, "codeg-relay/psk", 32)).not.toEqual(short)
  })
})

describe("noiseHkdf", () => {
  it("follows the Noise definition", async () => {
    const ck = hexDecode("11".repeat(32))
    const ikm = hexDecode("22".repeat(32))
    const [o1, o2, o3] = await noiseHkdf(ck, ikm, 3)
    const temp = await hmacSha256(ck, ikm)
    expect(o1).toEqual(await hmacSha256(temp, Uint8Array.of(1)))
    const in2 = concatBytes(o1, Uint8Array.of(2))
    const in3 = concatBytes(o2, Uint8Array.of(3))
    expect(o2).toEqual(await hmacSha256(temp, in2))
    expect(o3).toEqual(await hmacSha256(temp, in3))
    const two = await noiseHkdf(ck, ikm, 2)
    expect(two).toHaveLength(2)
    expect(two[0]).toEqual(o1)
    expect(two[1]).toEqual(o2)
  })
})
