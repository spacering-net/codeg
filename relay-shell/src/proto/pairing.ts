/**
 * Pairing material (protocol §9.3): the secret `S` splits into the relay
 * gate and the Noise PSK, so a relay that records the gate still cannot
 * complete the handshake.
 */
import {
  b64uDecode,
  b64uDecodeLen,
  b64uEncode,
  randomBytes,
  readU32be,
  sha256,
  utf8Decode,
  utf8Encode,
} from "./bytes.ts"
import { isHostId, normalizeOrigin } from "./codec.ts"
import { ProtoError } from "./errors.ts"
import { expectRelays, type LinkRelay } from "./frame.ts"
import { hkdf } from "./hkdf.ts"
import {
  expectObject,
  expectString,
  expectUint,
  parseJsonText,
} from "./wire.ts"

export const HKDF_INFO_GATE = "codeg-relay/gate"
export const HKDF_INFO_PSK = "codeg-relay/psk"
export const HKDF_INFO_SAS = "codeg-relay/sas"

export function generatePairingSecret(): Uint8Array {
  return randomBytes(32)
}

/** `gate = HKDF(S, "codeg-relay/gate", 32)`. */
export async function pairingGate(secret: Uint8Array): Promise<Uint8Array> {
  checkSecret(secret)
  return hkdf(secret, HKDF_INFO_GATE, 32)
}

/** `psk = HKDF(S, "codeg-relay/psk", 32)`. */
export async function pairingPsk(secret: Uint8Array): Promise<Uint8Array> {
  checkSecret(secret)
  return hkdf(secret, HKDF_INFO_PSK, 32)
}

function checkSecret(secret: Uint8Array): void {
  if (secret.length !== 32) {
    throw new ProtoError("bad_key", "pairing secret must be 32 bytes")
  }
}

/** `b64u(SHA-256(gate))`, what the Host arms relays with. */
export async function gateHash(gate: Uint8Array): Promise<string> {
  return b64uEncode(await sha256(gate))
}

/** `tokenHash = b64u(SHA-256(T))` of a device token. */
export async function tokenHash(token: Uint8Array): Promise<string> {
  return b64uEncode(await sha256(token))
}

/**
 * Six-digit verification code shown on both sides:
 * `u32be(HKDF(handshakeHash, "codeg-relay/sas", 4)) mod 1000000`, zero-padded.
 */
export async function sasCode(handshakeHash: Uint8Array): Promise<string> {
  const okm = await hkdf(handshakeHash, HKDF_INFO_SAS, 4)
  return String(readU32be(okm, 0) % 1_000_000).padStart(6, "0")
}

// ---------------------------------------------------------------------------
// Pairing link `https://<shell origin>/#pair=<b64u(UTF8(JSON))>`.

export interface PairingLinkPayload {
  v: 1
  hostId: string
  /** b64u of the Host's X25519 public key. */
  hostNoisePk: string
  /** b64u of the 32-byte pairing secret S. */
  s: string
  relays: LinkRelay[]
  /** Host display name. */
  name: string
  /** Unix seconds after which the link is no longer valid. */
  exp: number
}

export interface ParsedPairingLink {
  shellOrigin: string
  payload: PairingLinkPayload
}

const FRAGMENT_PREFIX = "pair="

/** JSON with the key order of protocol §9.3 (the Rust encoder's order). */
export function serializePairingPayload(p: PairingLinkPayload): string {
  return JSON.stringify({
    v: p.v,
    hostId: p.hostId,
    hostNoisePk: p.hostNoisePk,
    s: p.s,
    relays: p.relays.map((r) => ({ id: r.id, url: r.url })),
    name: p.name,
    exp: p.exp,
  })
}

export function buildPairingLink(
  shellOrigin: string,
  payload: PairingLinkPayload
): string {
  const origin = normalizeOrigin(shellOrigin)
  validatePairingPayload(payload)
  const encoded = b64uEncode(utf8Encode(serializePairingPayload(payload)))
  return `${origin}/#${FRAGMENT_PREFIX}${encoded}`
}

/** Parses a full pairing link. */
export function parsePairingLink(link: string): ParsedPairingLink {
  const hash = link.indexOf("#")
  if (hash < 0) throw new ProtoError("bad_link", "no fragment")
  let shellOrigin: string
  try {
    shellOrigin = normalizeOrigin(link.slice(0, hash))
  } catch {
    throw new ProtoError("bad_link", "origin")
  }
  return { shellOrigin, payload: parsePairingFragment(link.slice(hash)) }
}

/** True when `hash` (e.g. `location.hash`) carries a pairing payload. */
export function isPairingFragment(hash: string): boolean {
  const f = hash.startsWith("#") ? hash.slice(1) : hash
  return f.startsWith(FRAGMENT_PREFIX)
}

/** Parses `#pair=…` (leading `#` optional), e.g. from `location.hash`. */
export function parsePairingFragment(hash: string): PairingLinkPayload {
  const f = hash.startsWith("#") ? hash.slice(1) : hash
  if (!f.startsWith(FRAGMENT_PREFIX)) {
    throw new ProtoError("bad_link", "not a pairing fragment")
  }
  const encoded = f.slice(FRAGMENT_PREFIX.length)
  let json: unknown
  try {
    json = parseJsonText(utf8Decode(b64uDecode(encoded)))
  } catch {
    throw new ProtoError("bad_link", "payload encoding")
  }
  try {
    const o = expectObject(json, "pairing payload")
    const payload: PairingLinkPayload = {
      v: 1,
      hostId: expectString(o, "hostId"),
      hostNoisePk: expectString(o, "hostNoisePk"),
      s: expectString(o, "s"),
      relays: expectRelays(o),
      name: expectString(o, "name"),
      exp: expectUint(o, "exp"),
    }
    if (o.v !== 1) throw new ProtoError("bad_link", "version")
    validatePairingPayload(payload)
    return payload
  } catch (e) {
    if (e instanceof ProtoError && e.code === "bad_link") throw e
    throw new ProtoError("bad_link", e instanceof Error ? e.message : "")
  }
}

function validatePairingPayload(p: PairingLinkPayload): void {
  if (p.v !== 1) throw new ProtoError("bad_link", "version")
  if (!isHostId(p.hostId)) throw new ProtoError("bad_link", "hostId")
  b64uDecodeLen(p.hostNoisePk, 32)
  b64uDecodeLen(p.s, 32)
  if (!Number.isSafeInteger(p.exp) || p.exp < 0) {
    throw new ProtoError("bad_link", "exp")
  }
  if (p.relays.length === 0) throw new ProtoError("bad_link", "no relays")
  for (const r of p.relays) {
    if (r.id === "") throw new ProtoError("bad_link", "relay id")
    if (normalizeOrigin(r.url) !== r.url) {
      throw new ProtoError("bad_link", "relay url is not a normalized origin")
    }
  }
}

/** A link is usable while `now < exp` (Unix seconds). */
export function isPairingLinkExpired(
  payload: PairingLinkPayload,
  nowSec: number
): boolean {
  return nowSec >= payload.exp
}

export interface PairingLinkSecrets {
  secret: Uint8Array
  hostNoisePk: Uint8Array
}

/** Decoded secrets of a parsed link. */
export function pairingLinkSecrets(
  payload: PairingLinkPayload
): PairingLinkSecrets {
  return {
    secret: b64uDecodeLen(payload.s, 32),
    hostNoisePk: b64uDecodeLen(payload.hostNoisePk, 32),
  }
}
