import { sha256 } from "./bytes.ts"
import { ProtoError } from "./errors.ts"

const BASE32_ALPHABET = "abcdefghijklmnopqrstuvwxyz234567"

/** RFC 4648 base32, lowercase alphabet, no padding. */
export function base32LowerEncode(bytes: Uint8Array): string {
  let out = ""
  let buffer = 0
  let bits = 0
  for (let i = 0; i < bytes.length; i++) {
    buffer = ((buffer << 8) | bytes[i]) & 0xffff
    bits += 8
    while (bits >= 5) {
      out += BASE32_ALPHABET[(buffer >> (bits - 5)) & 31]
      bits -= 5
    }
  }
  if (bits > 0) {
    out += BASE32_ALPHABET[(buffer << (5 - bits)) & 31]
  }
  return out
}

/** `hostId = base32lower(SHA-256(hostEd25519Pk)[0..16])`, 26 characters. */
export async function hostIdFromPk(ed25519Pk: Uint8Array): Promise<string> {
  if (ed25519Pk.length !== 32) {
    throw new ProtoError("bad_key", "Ed25519 public key must be 32 bytes")
  }
  const digest = await sha256(ed25519Pk)
  return base32LowerEncode(digest.subarray(0, 16))
}

/**
 * Shape check for a host id from an untrusted source (links, storage): 26
 * base32 characters whose final 2 padding bits are zero, i.e. the canonical
 * encoding of 16 bytes.
 */
export function isHostId(value: unknown): value is string {
  if (typeof value !== "string" || !/^[a-z2-7]{26}$/.test(value)) {
    return false
  }
  return (BASE32_ALPHABET.indexOf(value[25]) & 0x03) === 0
}

const DEFAULT_PORTS: Record<string, string> = { http: "80", https: "443" }
const SCHEME_MAP: Record<string, string> = {
  http: "http",
  https: "https",
  ws: "http",
  wss: "https",
}

/**
 * Normalizes a relay origin (protocol §1): lowercase scheme and host, IDN to
 * punycode, `ws`→`http`, `wss`→`https`, default port dropped, no path.
 *
 * Deliberately stricter than the WHATWG URL parser, which repairs a lot of
 * input (backslashes, `https:host` without slashes, `127.1`, leading-zero
 * ports, embedded tabs). Every input this function accepts must normalize to
 * the same string in the Rust implementation, so anything a lenient parser
 * would have to "fix" is rejected instead: userinfo, query, fragment, a path
 * other than `/`, percent escapes, whitespace, an empty or non-canonical port,
 * non-canonical IPv4/IPv6 literals and empty DNS labels.
 */
export function normalizeOrigin(input: string): string {
  if (typeof input !== "string" || input.length === 0) {
    throw new ProtoError("bad_origin", "empty")
  }
  // Control characters, space, DEL and characters the WHATWG parser treats
  // specially (`\` as `/`, `%` decoding, `@` userinfo, `?`/`#`).
  for (let i = 0; i < input.length; i++) {
    const c = input.charCodeAt(i)
    if (c <= 0x20 || c === 0x7f) {
      throw new ProtoError("bad_origin", "forbidden character")
    }
  }
  if (/[\\%@?#]/.test(input)) {
    throw new ProtoError("bad_origin", "forbidden character")
  }
  const m = /^([A-Za-z][A-Za-z0-9+.-]*):\/\/([^/]+)\/?$/.exec(input)
  if (!m) {
    throw new ProtoError("bad_origin", "expected scheme://host[:port][/]")
  }
  const scheme = SCHEME_MAP[m[1].toLowerCase()]
  if (!scheme) {
    throw new ProtoError("bad_origin", "scheme must be http(s) or ws(s)")
  }
  const authority = m[2]

  let host: string
  let port = ""
  if (authority.startsWith("[")) {
    const close = authority.indexOf("]")
    if (close < 0) throw new ProtoError("bad_origin", "unterminated IPv6")
    host = authority.slice(0, close + 1)
    const rest = authority.slice(close + 1)
    if (rest !== "") {
      if (!rest.startsWith(":")) throw new ProtoError("bad_origin", "port")
      port = rest.slice(1)
      if (port === "") throw new ProtoError("bad_origin", "empty port")
    }
  } else {
    const parts = authority.split(":")
    if (parts.length > 2) throw new ProtoError("bad_origin", "port")
    host = parts[0]
    if (parts.length === 2) {
      port = parts[1]
      if (port === "") throw new ProtoError("bad_origin", "empty port")
    }
  }
  if (host === "") throw new ProtoError("bad_origin", "empty host")
  if (port !== "") {
    if (!/^[1-9][0-9]{0,4}$/.test(port) || Number(port) > 65535) {
      throw new ProtoError("bad_origin", "port")
    }
    if (DEFAULT_PORTS[scheme] === port) port = ""
  }

  let hostname: string
  try {
    hostname = new URL(`${scheme}://${host}/`).hostname
  } catch {
    throw new ProtoError("bad_origin", "host")
  }
  if (hostname === "") throw new ProtoError("bad_origin", "empty host")
  const lowered = host.toLowerCase()
  if (hostname.startsWith("[")) {
    // Accept only IPv6 literals already in the canonical (RFC 5952) form up
    // to case; other spellings are not reproduced by every parser.
    if (hostname !== lowered) {
      throw new ProtoError("bad_origin", "non-canonical IPv6 literal")
    }
  } else if (/^[0-9.]+$/.test(hostname) && hostname !== lowered) {
    // The WHATWG parser rewrote an IPv4 shorthand (`127.1`, hex, octal).
    throw new ProtoError("bad_origin", "non-canonical IPv4 literal")
  } else if (hostname.split(".").some((label) => label === "")) {
    throw new ProtoError("bad_origin", "empty DNS label")
  }
  return `${scheme}://${hostname}${port === "" ? "" : `:${port}`}`
}

/** `https://x` → `wss://x`, `http://x` → `ws://x`; input must be normalized. */
export function originToWebSocketBase(origin: string): string {
  if (origin.startsWith("https://")) return `wss://${origin.slice(8)}`
  if (origin.startsWith("http://")) return `ws://${origin.slice(7)}`
  throw new ProtoError("bad_origin", "not a normalized origin")
}
