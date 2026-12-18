// @vitest-environment node

import { describe, expect, it } from "vitest"

import { utf8Encode } from "./bytes.ts"
import {
  base32LowerEncode,
  hostIdFromPk,
  isHostId,
  normalizeOrigin,
  originToWebSocketBase,
} from "./codec.ts"
import { ProtoError } from "./errors.ts"

describe("base32 and hostId", () => {
  it("matches RFC 4648 base32 (lowercase, unpadded)", () => {
    const cases: [string, string][] = [
      ["", ""],
      ["f", "my"],
      ["fo", "mzxq"],
      ["foo", "mzxw6"],
      ["foob", "mzxw6yq"],
      ["fooba", "mzxw6ytb"],
      ["foobar", "mzxw6ytboi"],
    ]
    for (const [plain, encoded] of cases) {
      expect(base32LowerEncode(utf8Encode(plain))).toBe(encoded)
    }
  })

  it("derives a 26-character canonical host id", async () => {
    const id = await hostIdFromPk(new Uint8Array(32).fill(1))
    expect(id).toHaveLength(26)
    expect(isHostId(id)).toBe(true)
    expect(await hostIdFromPk(new Uint8Array(32).fill(1))).toBe(id)
    expect(await hostIdFromPk(new Uint8Array(32).fill(2))).not.toBe(id)
  })

  it("rejects keys of the wrong size", async () => {
    await expect(hostIdFromPk(new Uint8Array(31))).rejects.toThrow(ProtoError)
  })

  it("validates host id shape", () => {
    expect(isHostId("fvyrmqvxe2yeialcpsu7xlbs6u")).toBe(true)
    expect(isHostId("fvyrmqvxe2yeialcpsu7xlbs6v")).toBe(false)
    expect(isHostId("FVYRMQVXE2YEIALCPSU7XLBS6U")).toBe(false)
    expect(isHostId("fvyrmqvxe2yeialcpsu7xlbs6")).toBe(false)
    expect(isHostId(42)).toBe(false)
  })
})

describe("normalizeOrigin", () => {
  it.each([
    ["WSS://Relay.Example.com:443/", "https://relay.example.com"],
    ["https://relay.example.com/", "https://relay.example.com"],
    ["ws://relay.example.com:80", "http://relay.example.com"],
    ["ws://relay.example.com:443", "http://relay.example.com:443"],
    ["https://relay.example.com:8443", "https://relay.example.com:8443"],
    ["HTTPS://MÜNCHEN.example", "https://xn--mnchen-3ya.example"],
    ["https://bücher.example", "https://xn--bcher-kva.example"],
    ["http://10.0.0.5:80", "http://10.0.0.5"],
    ["http://[::1]:8080", "http://[::1]:8080"],
    ["https://[2001:DB8::1]:443", "https://[2001:db8::1]"],
  ])("normalizes %s", (input, expected) => {
    expect(normalizeOrigin(input)).toBe(expected)
  })

  it.each([
    "",
    "relay.example.com",
    "https:relay.example.com",
    "ftp://relay.example.com",
    "https://user@relay.example.com",
    "https://relay.example.com/path",
    "https://relay.example.com//",
    "https://relay.example.com/?",
    "https://relay.example.com#x",
    "https://relay.example.com\\",
    "https://relay.example.com:",
    "https://relay.example.com:0443",
    "https://relay.example.com:65536",
    " https://relay.example.com",
    "https://re%6Cay.example.com",
    "https://relay..example.com",
    "https://relay.example.com.",
    "https://127.1",
    "https://[0:0:0:0:0:0:0:1]",
    "https://[::1",
  ])("rejects %j", (input) => {
    expect(() => normalizeOrigin(input)).toThrow(ProtoError)
  })

  it("is idempotent", () => {
    const once = normalizeOrigin("WSS://Bücher.Example:8443/")
    expect(normalizeOrigin(once)).toBe(once)
  })

  it("maps origins to WebSocket bases", () => {
    expect(originToWebSocketBase("https://a.example")).toBe("wss://a.example")
    expect(originToWebSocketBase("http://a.example:80")).toBe(
      "ws://a.example:80"
    )
  })
})
