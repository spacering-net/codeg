/**
 * Compact JWS with EdDSA (Ed25519), as used by SpaceRing relay tokens
 * (protocol §8.2). The Shell never verifies tokens; this exists so the test
 * vectors are produced and checked by the same rules the relay applies.
 */
import {
  b64uDecode,
  b64uDecodeLen,
  b64uEncode,
  utf8Decode,
  utf8Encode,
} from "./bytes.ts"
import { isHostId } from "./codec.ts"
import { ed25519Sign, ed25519Verify } from "./keys.ts"
import { isObject, type JsonObject } from "./wire.ts"

export const RELAY_TOKEN_AUDIENCE = "codeg-relay"
/** Allowed clock skew on `iat`/`exp`, seconds. */
export const RELAY_TOKEN_SKEW = 60
/** Longest accepted `exp - iat`, seconds. */
export const RELAY_TOKEN_MAX_LIFETIME = 21_600
/** Longest token parsed at all, characters. */
export const RELAY_TOKEN_MAX_LEN = 8192

export interface Jwk {
  kty: string
  crv: string
  x: string
  kid: string
  alg?: string
  use?: string
}

export interface Jwks {
  keys: Jwk[]
}

export interface RelayLimits {
  hosts: number
  devices: number
  conns: number
  /** Bytes per second over both directions; 0 = unlimited. */
  bps: number
}

export interface RelayClaims {
  iss: string
  aud: string
  /** SpaceRing number as a canonical decimal u64 (no sign, no leading 0). */
  sub: string
  /** A well-formed host id. */
  hid: string
  /** `free` or `paid` today; other values pass through unchanged. */
  tier: string
  lim: RelayLimits
  iat: number
  exp: number
  jti: string
}

/**
 * Failure reasons, checked in this order: `malformed` (longer than 8192
 * characters, or not three b64u parts with JSON objects for header and
 * claims), `bad_header` (alg ≠ EdDSA, missing or empty kid, `crit`, typ other
 * than JWT in any letter case), `unknown_kid`, `bad_signature`, `bad_claims`
 * (missing or mistyped claims, `aud` not a single string, `sub` not a
 * canonical decimal u64, `hid` not a host id), `bad_issuer`, `bad_audience`,
 * `bad_claims` again for `exp <= iat`, `lifetime` (`exp - iat > 21600`),
 * `not_yet_valid` (`now < iat - 60`), `expired` (`now >= exp + 60`).
 */
export type JwsError =
  | "malformed"
  | "bad_header"
  | "unknown_kid"
  | "bad_signature"
  | "bad_claims"
  | "bad_issuer"
  | "bad_audience"
  | "lifetime"
  | "not_yet_valid"
  | "expired"

export type JwsVerifyResult =
  | { ok: true; claims: RelayClaims }
  | { ok: false; error: JwsError }

function decodeJsonPart(part: string): JsonObject | null {
  try {
    const v: unknown = JSON.parse(utf8Decode(b64uDecode(part)))
    return isObject(v) ? v : null
  } catch {
    return null
  }
}

/**
 * An integer claim in 0..=2^53-1, the range the Rust verifier accepts too
 * (`iat`, `exp`, `lim.bps`).
 */
function isUint(v: unknown): v is number {
  return typeof v === "number" && Number.isSafeInteger(v) && v >= 0
}

/** `lim.hosts`, `lim.devices` and `lim.conns` are u32 on the relay. */
function isU32(v: unknown): v is number {
  return isUint(v) && v <= 0xffffffff
}

const U64_MAX = BigInt("18446744073709551615")

/** A SpaceRing number: canonical decimal (no sign, no leading zeros), u64. */
function isSubject(v: unknown): v is string {
  return (
    typeof v === "string" && /^(0|[1-9][0-9]*)$/.test(v) && BigInt(v) <= U64_MAX
  )
}

function parseClaims(o: JsonObject): RelayClaims | null {
  const { iss, aud, sub, hid, tier, lim, iat, exp, jti } = o
  if (
    typeof iss !== "string" ||
    typeof aud !== "string" ||
    !isSubject(sub) ||
    !isHostId(hid) ||
    typeof tier !== "string" ||
    !isObject(lim) ||
    !isUint(iat) ||
    !isUint(exp) ||
    typeof jti !== "string"
  ) {
    return null
  }
  const { hosts, devices, conns, bps } = lim
  if (!isU32(hosts) || !isU32(devices) || !isU32(conns) || !isUint(bps)) {
    return null
  }
  return {
    iss,
    aud,
    sub,
    hid,
    tier,
    lim: { hosts, devices, conns, bps },
    iat,
    exp,
    jti,
  }
}

/** The `kid` of a token's header, without verifying anything. */
export function tokenKid(token: string): string | null {
  const parts = token.split(".")
  if (parts.length !== 3) return null
  const header = decodeJsonPart(parts[0])
  return header && typeof header.kid === "string" ? header.kid : null
}

/** Verifies a SpaceRing relay token at Unix time `now` (seconds). */
export async function verifyRelayToken(
  token: string,
  jwks: Jwks,
  issuer: string,
  now: number
): Promise<JwsVerifyResult> {
  const fail = (error: JwsError): JwsVerifyResult => ({ ok: false, error })
  if (token.length > RELAY_TOKEN_MAX_LEN) return fail("malformed")
  const parts = token.split(".")
  if (parts.length !== 3) return fail("malformed")
  const [headerB64, claimsB64, sigB64] = parts
  const header = decodeJsonPart(headerB64)
  const claimsJson = decodeJsonPart(claimsB64)
  let sig: Uint8Array
  try {
    sig = b64uDecode(sigB64)
  } catch {
    return fail("malformed")
  }
  if (!header || !claimsJson) return fail("malformed")

  if (header.alg !== "EdDSA") return fail("bad_header")
  if (typeof header.kid !== "string" || header.kid === "") {
    return fail("bad_header")
  }
  if ("crit" in header) return fail("bad_header")
  if (
    header.typ !== undefined &&
    (typeof header.typ !== "string" || header.typ.toUpperCase() !== "JWT")
  ) {
    return fail("bad_header")
  }

  const jwk = jwks.keys.find((k) => k.kid === header.kid)
  if (!jwk) return fail("unknown_kid")
  let pk: Uint8Array
  try {
    if (jwk.kty !== "OKP" || jwk.crv !== "Ed25519") throw new Error("kty")
    if (jwk.alg !== undefined && jwk.alg !== "EdDSA") throw new Error("alg")
    if (jwk.use !== undefined && jwk.use !== "sig") throw new Error("use")
    pk = b64uDecodeLen(jwk.x, 32)
  } catch {
    // A key we cannot use is as good as no key.
    return fail("unknown_kid")
  }
  const signingInput = utf8Encode(`${headerB64}.${claimsB64}`)
  if (!(await ed25519Verify(pk, signingInput, sig))) {
    return fail("bad_signature")
  }

  const claims = parseClaims(claimsJson)
  if (!claims) return fail("bad_claims")
  if (claims.iss !== issuer) return fail("bad_issuer")
  if (claims.aud !== RELAY_TOKEN_AUDIENCE) return fail("bad_audience")
  if (claims.exp <= claims.iat) return fail("bad_claims")
  if (claims.exp - claims.iat > RELAY_TOKEN_MAX_LIFETIME) {
    return fail("lifetime")
  }
  if (now < claims.iat - RELAY_TOKEN_SKEW) return fail("not_yet_valid")
  if (now >= claims.exp + RELAY_TOKEN_SKEW) return fail("expired")
  return { ok: true, claims }
}

/**
 * Signs `claims` as a compact JWS. The header is serialized exactly as given,
 * so tests can also produce invalid headers.
 */
export async function signJws(
  header: JsonObject,
  claims: JsonObject,
  privateKey: CryptoKey
): Promise<string> {
  const h = b64uEncode(utf8Encode(JSON.stringify(header)))
  const c = b64uEncode(utf8Encode(JSON.stringify(claims)))
  const sig = await ed25519Sign(privateKey, utf8Encode(`${h}.${c}`))
  return `${h}.${c}.${b64uEncode(sig)}`
}

/** An Ed25519 public key as a relay-token JWK. */
export function ed25519Jwk(kid: string, publicKey: Uint8Array): Jwk {
  return {
    kty: "OKP",
    crv: "Ed25519",
    x: b64uEncode(publicKey),
    kid,
    alg: "EdDSA",
    use: "sig",
  }
}
