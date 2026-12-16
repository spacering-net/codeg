// @vitest-environment node

import { describe, expect, it } from "vitest"

import {
  b64uDecode,
  b64uDecodeLen,
  b64uEncode,
  bytesEqual,
  concatBytes,
  hexDecode,
  hexEncode,
  readU32be,
  u32be,
  utf8Decode,
  utf8Encode,
} from "./bytes.ts"
import { ProtoError } from "./errors.ts"

describe("base64url", () => {
  it("matches RFC 4648 test vectors without padding", () => {
    const cases: [string, string][] = [
      ["", ""],
      ["f", "Zg"],
      ["fo", "Zm8"],
      ["foo", "Zm9v"],
      ["foob", "Zm9vYg"],
      ["fooba", "Zm9vYmE"],
      ["foobar", "Zm9vYmFy"],
    ]
    for (const [plain, encoded] of cases) {
      expect(b64uEncode(utf8Encode(plain))).toBe(encoded)
      expect(utf8Decode(b64uDecode(encoded))).toBe(plain)
    }
  })

  it("uses the url-safe alphabet", () => {
    const bytes = Uint8Array.of(0xfb, 0xff, 0xbf)
    expect(b64uEncode(bytes)).toBe("-_-_")
    expect(b64uDecode("-_-_")).toEqual(bytes)
  })

  it("round-trips every length", () => {
    for (let len = 0; len < 70; len++) {
      const bytes = new Uint8Array(len).map((_, i) => (i * 37 + len) & 255)
      expect(b64uDecode(b64uEncode(bytes))).toEqual(bytes)
    }
  })

  it("rejects padding, standard alphabet and junk", () => {
    for (const bad of ["Zg==", "Zm8=", "Zm+v", "Zm/v", "Zm9 v", "Z", "Zm9vY"]) {
      expect(() => b64uDecode(bad)).toThrow(ProtoError)
    }
  })

  it("rejects non-zero trailing bits", () => {
    expect(() => b64uDecode("Zh")).toThrow(ProtoError)
    expect(() => b64uDecode("Zm9")).toThrow(ProtoError)
    expect(b64uDecode("Zm8")).toEqual(utf8Encode("fo"))
  })

  it("checks exact lengths", () => {
    const key = new Uint8Array(32).fill(7)
    expect(b64uDecodeLen(b64uEncode(key), 32)).toEqual(key)
    expect(() => b64uDecodeLen(b64uEncode(key), 31)).toThrow(ProtoError)
  })
})

describe("hex, utf8 and helpers", () => {
  it("hex round-trips and rejects junk", () => {
    const bytes = Uint8Array.of(0, 1, 0xab, 0xff)
    expect(hexEncode(bytes)).toBe("0001abff")
    expect(hexDecode("0001ABff")).toEqual(bytes)
    expect(() => hexDecode("abc")).toThrow(ProtoError)
    expect(() => hexDecode("zz")).toThrow(ProtoError)
  })

  it("decodes UTF-8 strictly", () => {
    expect(utf8Decode(utf8Encode("核对码 ✓"))).toBe("核对码 ✓")
    expect(() => utf8Decode(Uint8Array.of(0xc3, 0x28))).toThrow(ProtoError)
  })

  it("concatenates, compares and reads integers", () => {
    const joined = concatBytes(Uint8Array.of(1), new Uint8Array(0), u32be(258))
    expect(joined).toEqual(Uint8Array.of(1, 0, 0, 1, 2))
    expect(readU32be(joined, 1)).toBe(258)
    expect(readU32be(u32be(0xffffffff), 0)).toBe(0xffffffff)
    expect(bytesEqual(Uint8Array.of(1, 2), Uint8Array.of(1, 2))).toBe(true)
    expect(bytesEqual(Uint8Array.of(1, 2), Uint8Array.of(1, 3))).toBe(false)
    expect(bytesEqual(Uint8Array.of(1), Uint8Array.of(1, 2))).toBe(false)
  })
})
