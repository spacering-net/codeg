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
import {
  ed25519Sign,
  generateEd25519,
  type Ed25519KeyPair,
} from "./keys.ts"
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
  ["empty kid", header({ kid: "" }), {}, "bad_header"],
  ["crit", header({ crit: ["exp"] }), {}, "bad_header"],
  ["typ", header({ typ: "JOSE+JSON" }), {}, "bad_header"],
  ["non-string typ", header({ typ: 1 }), {}, "bad_header"],
  ["unknown kid", header({ kid: "k2" }), {}, "unknown_kid"],
  ["wrong issuer", header(), { iss: "https://x.example" }, "bad_issuer"],
  ["wrong audience", header(), { aud: "other" }, "bad_audience"],
  ["array audience", header(), { aud: ["codeg-relay"] }, "bad_claims"],
  [
    "array audience with another value",
    header(),
    { aud: ["other", "codeg-relay"] },
    "bad_claims",
  ],
  ["non-string tier", header(), { tier: 1 }, "bad_claims"],
  ["empty sub", header(), { sub: "" }, "bad_claims"],
  ["sub with a leading zero", header(), { sub: "01" }, "bad_claims"],
  ["signed sub", header(), { sub: "+1" }, "bad_claims"],
  ["negative sub", header(), { sub: "-1" }, "bad_claims"],
  ["non-decimal sub", header(), { sub: "12a" }, "bad_claims"],
  ["sub over u64", header(), { sub: "18446744073709551616" }, "bad_claims"],
  ["numeric sub", header(), { sub: 1234 }, "bad_claims"],
  ["empty hid", header(), { hid: "" }, "bad_claims"],
  [
    "uppercase hid",
    header(),
    { hid: "FVYRMQVXE2YEIALCPSU7XLBS6U" },
    "bad_claims",
  ],
  ["short hid", header(), { hid: "fvyrmqvxe2yeialcpsu7xlbs6" }, "bad_claims"],
  [
    "hid with non-zero trailing bits",
    header(),
    { hid: "fvyrmqvxe2yeialcpsu7xlbs6v" },
    "bad_claims",
  ],
  ["missing lim", header(), { lim: null }, "bad_claims"],
  ["long lifetime", header(), { exp: IAT + 21_601 }, "lifetime"],
  ["exp equal to iat", header(), { exp: IAT }, "bad_claims"],
  ["exp before iat", header(), { exp: IAT - 1 }, "bad_claims"],
]

describe("relay token verification", () => {
  it("accepts a valid token and returns its claims", async () => {
    const { key, jwks } = await setup()
    const token = await signJws(header(), CLAIMS, key.privateKey)
    expect(tokenKid(token)).toBe("k1")
    const result = await verifyRelayToken(token, jwks, ISSUER, IAT + 10)
    expect(result).toEqual({ ok: true, claims: CLAIMS })
  })

  it.each([
    [{ sub: "0" }],
    [{ sub: "18446744073709551615" }],
    [{ tier: "team" }],
    // Six hours, what SpaceRing issues, is the longest accepted lifetime.
    [{ exp: IAT + 21_600 }],
  ])("accepts claims %j", async (overrides: JsonObject) => {
    const { key, jwks } = await setup()
    const claims = { ...CLAIMS, ...overrides }
    const token = await signJws(header(), claims, key.privateKey)
    const result = await verifyRelayToken(token, jwks, ISSUER, IAT + 10)
    expect(result).toEqual({ ok: true, claims })
  })

  it.each(["jwt", "Jwt"])("accepts typ %s", async (typ) => {
    const { key, jwks } = await setup()
    const token = await signJws(header({ typ }), CLAIMS, key.privateKey)
    const result = await verifyRelayToken(token, jwks, ISSUER, IAT + 10)
    expect(result.ok).toBe(true)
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
    // Padding on any segment, even under a valid signature.
    expect(await verify(`${token}=`)).toEqual({
      ok: false,
      error: "malformed",
    })
    const c = token.split(".")[1]
    for (const input of [`${h}=.${c}`, `${h}.${c}=`]) {
      const sig = await ed25519Sign(key.privateKey, utf8Encode(input))
      expect(await verify(`${input}.${b64uEncode(sig)}`)).toEqual({
        ok: false,
        error: "malformed",
      })
    }
    // Over 8192 characters, whatever the content.
    const long = await signJws(
      header(),
      { ...CLAIMS, pad: "x".repeat(7000) },
      key.privateKey
    )
    expect(long.length).toBeGreaterThan(8192)
    expect(await verify(long)).toEqual({ ok: false, error: "malformed" })
  })
})
