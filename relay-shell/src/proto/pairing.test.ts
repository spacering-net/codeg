// @vitest-environment node

import { describe, expect, it } from "vitest"

import { b64uEncode, sha256, utf8Encode } from "./bytes.ts"
import { ProtoError } from "./errors.ts"
import { hkdf } from "./hkdf.ts"
import {
  buildPairingLink,
  gateHash,
  isPairingFragment,
  isPairingLinkExpired,
  pairingGate,
  pairingLinkSecrets,
  pairingPsk,
  parsePairingFragment,
  parsePairingLink,
  sasCode,
  tokenHash,
  type PairingLinkPayload,
} from "./pairing.ts"

const S = new Uint8Array(32).map((_, i) => i)
const NOISE_PK = new Uint8Array(32).fill(0x42)

function payload(overrides: Partial<PairingLinkPayload> = {}) {
  const base: PairingLinkPayload = {
    v: 1,
    hostId: "fvyrmqvxe2yeialcpsu7xlbs6u",
    hostNoisePk: b64uEncode(NOISE_PK),
    s: b64uEncode(S),
    relays: [
      { id: "srn-hk", url: "https://hk.relay.spacering.net" },
      { id: "7", url: "https://relay.example.com:8443" },
    ],
    name: "张三的 MacBook Pro",
    exp: 1797293100,
  }
  return { ...base, ...overrides }
}

function linkWithText(text: string): string {
  return `https://relay.spacering.net/#pair=${b64uEncode(utf8Encode(text))}`
}

function rawLink(json: unknown): string {
  return linkWithText(JSON.stringify(json))
}

const UNNORMALIZED_RELAY = [{ id: "1", url: "wss://Relay.example.com" }]

describe("pairing secrets", () => {
  it("derives gate and psk with distinct HKDF labels", async () => {
    const gate = await pairingGate(S)
    const psk = await pairingPsk(S)
    expect(gate).toEqual(await hkdf(S, "codeg-relay/gate", 32))
    expect(psk).toEqual(await hkdf(S, "codeg-relay/psk", 32))
    expect(gate).not.toEqual(psk)
    expect(await gateHash(gate)).toBe(b64uEncode(await sha256(gate)))
    await expect(pairingGate(new Uint8Array(16))).rejects.toThrow(ProtoError)
  })

  it("hashes device tokens as b64u SHA-256", async () => {
    const t = new Uint8Array(32).fill(9)
    const hash = await tokenHash(t)
    expect(hash).toHaveLength(43)
    expect(hash).toBe(b64uEncode(await sha256(t)))
  })

  it("formats the SAS as six digits", async () => {
    for (let i = 0; i < 20; i++) {
      const h = await sha256(utf8Encode(`h${i}`))
      const sas = await sasCode(h)
      expect(sas).toMatch(/^[0-9]{6}$/)
      const okm = await hkdf(h, "codeg-relay/sas", 4)
      const n = new DataView(okm.buffer).getUint32(0) % 1_000_000
      expect(Number(sas)).toBe(n)
    }
  })
})

describe("pairing link", () => {
  it("round-trips", () => {
    const p = payload()
    const link = buildPairingLink("HTTPS://Relay.SpaceRing.net/", p)
    expect(link.startsWith("https://relay.spacering.net/#pair=")).toBe(true)
    const parsed = parsePairingLink(link)
    expect(parsed.shellOrigin).toBe("https://relay.spacering.net")
    expect(parsed.payload).toEqual(p)
    const hash = link.slice(link.indexOf("#"))
    expect(isPairingFragment(hash)).toBe(true)
    expect(parsePairingFragment(hash)).toEqual(p)
    const secrets = pairingLinkSecrets(parsed.payload)
    expect(secrets.secret).toEqual(S)
    expect(secrets.hostNoisePk).toEqual(NOISE_PK)
  })

  it("serializes keys in protocol order", () => {
    const link = buildPairingLink("https://relay.spacering.net", payload())
    const fragment = parsePairingFragment(link.slice(link.indexOf("#")))
    expect(Object.keys(fragment)).toEqual([
      "v",
      "hostId",
      "hostNoisePk",
      "s",
      "relays",
      "name",
      "exp",
    ])
  })

  it("reports expiry", () => {
    expect(isPairingLinkExpired(payload({ exp: 100 }), 99)).toBe(false)
    expect(isPairingLinkExpired(payload({ exp: 100 }), 100)).toBe(true)
  })

  it.each([
    ["no fragment", "https://relay.spacering.net/"],
    ["other fragment", "https://relay.spacering.net/#key=crk_x"],
    ["bad base64", "https://relay.spacering.net/#pair=***"],
    ["padded base64", `${rawLink(payload())}=`],
    ["not JSON", linkWithText("x")],
    ["bad origin", rawLink(payload()).replace("https://", "ftp://")],
    ["wrong version", rawLink({ ...payload(), v: 2 })],
    ["bad host id", rawLink(payload({ hostId: "nope" }))],
    ["short noise key", rawLink(payload({ hostNoisePk: "AAAA" }))],
    ["short secret", rawLink(payload({ s: b64uEncode(new Uint8Array(16)) }))],
    ["no relays", rawLink(payload({ relays: [] }))],
    ["unnormalized relay", rawLink(payload({ relays: UNNORMALIZED_RELAY }))],
    ["negative exp", rawLink(payload({ exp: -1 }))],
    ["missing name", rawLink({ ...payload(), name: undefined })],
  ])("rejects %s", (_, link) => {
    let error: unknown
    try {
      parsePairingLink(link)
    } catch (e) {
      error = e
    }
    expect(error).toBeInstanceOf(ProtoError)
    expect((error as ProtoError).code).toBe("bad_link")
  })
})
