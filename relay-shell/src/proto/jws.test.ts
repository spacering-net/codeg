// @vitest-environment node

import { describe, expect, it } from "vitest"

import { b64uEncode, utf8Encode } from "./bytes.ts"
import {
  ed25519Jwk,
  signJws,
  tokenKid,
  verifyRelayToken,
  type Jwks,
} from "./jws.ts"
import { generateEd25519, type Ed25519KeyPair } from "./keys.ts"
import type { JsonObject } from "./wire.ts"

const ISSUER = "https://spacering.net"
const IAT = 1797292800

const CLAIMS: JsonObject = {
  iss: ISSUER,
  aud: "codeg-relay",
  sub: "1234",
  hid: "fvyrmqvxe2yeialcpsu7xlbs6u",
  tier: "free",
  lim: { hosts: 2, devices: 4, conns: 4, bps: 2097152 },
  iat: IAT,
  exp: IAT + 3600,
  jti: "rt_1",
}

async function setup(): Promise<{ key: Ed25519KeyPair; jwks: Jwks }> {
  const key = await generateEd25519()
  return { key, jwks: { keys: [ed25519Jwk("k1", key.publicKey)] } }
}

function header(extra: JsonObject = {}): JsonObject {
  return { alg: "EdDSA", kid: "k1", typ: "JWT", ...extra }
}

/** [name, header, claim overrides, expected error] */
const REJECTIONS: [string, JsonObject, JsonObject, string][] = [
  ["alg none", header({ alg: "none" }), {}, "bad_header"],
  ["missing kid", { alg: "EdDSA", typ: "JWT" }, {}, "bad_header"],
  ["crit", header({ crit: ["exp"] }), {}, "bad_header"],
  ["typ", header({ typ: "JOSE+JSON" }), {}, "bad_header"],
  ["unknown kid", header({ kid: "k2" }), {}, "unknown_kid"],
  ["wrong issuer", header(), { iss: "https://x.example" }, "bad_issuer"],
  ["wrong audience", header(), { aud: "other" }, "bad_audience"],
  ["array audience", header(), { aud: ["codeg-relay"] }, "bad_claims"],
  ["bad tier", header(), { tier: "gold" }, "bad_claims"],
  ["missing lim", header(), { lim: null }, "bad_claims"],
  ["long lifetime", header(), { exp: IAT + 3601 }, "lifetime"],
]

describe("relay token verification", () => {
  it("accepts a valid token and returns its claims", async () => {
    const { key, jwks } = await setup()
    const token = await signJws(header(), CLAIMS, key.privateKey)
    expect(tokenKid(token)).toBe("k1")
    const result = await verifyRelayToken(token, jwks, ISSUER, IAT + 10)
    expect(result).toEqual({ ok: true, claims: CLAIMS })
  })

  it("applies 60 s of skew on both ends", async () => {
    const { key, jwks } = await setup()
    const token = await signJws(header(), CLAIMS, key.privateKey)
    const at = (now: number) => verifyRelayToken(token, jwks, ISSUER, now)
    expect((await at(IAT - 60)).ok).toBe(true)
    expect(await at(IAT - 61)).toEqual({ ok: false, error: "not_yet_valid" })
    expect((await at(IAT + 3600 + 59)).ok).toBe(true)
    expect(await at(IAT + 3600 + 60)).toEqual({ ok: false, error: "expired" })
  })

  it.each(REJECTIONS)("rejects %s", async (_, h, claimOverrides, error) => {
    const { key, jwks } = await setup()
    const claims = { ...CLAIMS, ...claimOverrides }
    const token = await signJws(h, claims, key.privateKey)
    const result = await verifyRelayToken(token, jwks, ISSUER, IAT + 10)
    expect(result).toEqual({ ok: false, error })
  })

  it("rejects bad signatures and malformed tokens", async () => {
    const { key, jwks } = await setup()
    const other = await generateEd25519()
    const forged = await signJws(header(), CLAIMS, other.privateKey)
    const verify = (token: string) =>
      verifyRelayToken(token, jwks, ISSUER, IAT + 10)
    expect(await verify(forged)).toEqual({ ok: false, error: "bad_signature" })
    const token = await signJws(header(), CLAIMS, key.privateKey)
    const [h, , s] = token.split(".")
    const forgedClaims = JSON.stringify({ ...CLAIMS, sub: "9" })
    const swapped = b64uEncode(utf8Encode(forgedClaims))
    expect(await verify(`${h}.${swapped}.${s}`)).toEqual({
      ok: false,
      error: "bad_signature",
    })
    for (const bad of ["", "a.b", "a.b.c.d", `${h}.!!.${s}`, `${h}.e30.x=`]) {
      expect(await verify(bad)).toEqual({ ok: false, error: "malformed" })
    }
  })
})
