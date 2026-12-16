/**
 * Constants and the JSON messages the Device exchanges with a relay (plain
 * WebSocket text frames before the tunnel starts) and with the Host (Noise
 * handshake payloads).
 */
import { b64uDecodeLen, b64uEncode } from "./bytes.ts"
import { isHostId, originToWebSocketBase } from "./codec.ts"
import { ProtoError } from "./errors.ts"

export const PROTOCOL_VERSION = 1

/** Request bodies the Shell service worker forwards (100 MiB). */
export const SW_MAX_REQUEST_BODY = 104_857_600
/** Largest single file `shellUpload` accepts (512 MiB). */
export const SHELL_UPLOAD_MAX_FILE = 536_870_912
/** `shellUpload` reads files in slices of this size. */
export const SHELL_UPLOAD_SLICE = 61_440

/** One binary WebSocket frame, i.e. one Noise message. */
export const MAX_NOISE_MESSAGE = 65_535
/** Noise transport plaintext = 65535 − 16-byte tag. */
export const MAX_FRAME_PLAINTEXT = 65_519
/** Frame payload = plaintext − 10-byte frame header. */
export const MAX_FRAME_PAYLOAD = 65_509

/** Per-stream DATA send window (bytes). */
export const STREAM_WINDOW = 262_144
/** Per-connection DATA send window (bytes). */
export const CONN_WINDOW = 4_194_304
/** A sender blocked on credit this long closes the tunnel. */
export const CREDIT_STALL_TIMEOUT_MS = 30_000
/** Streams one tunnel may have open at once; the Host refuses any beyond. */
export const MAX_STREAMS = 128

/** Largest reassembled WebSocket message (64 MiB). */
export const MAX_WS_MESSAGE = 67_108_864
/** All partial WebSocket messages of one tunnel together (96 MiB). */
export const MAX_REASSEMBLY = 100_663_296

/** Tunnel PING interval and the silence after which the tunnel is closed. */
export const TUNNEL_PING_INTERVAL_MS = 25_000
export const TUNNEL_IDLE_TIMEOUT_MS = 60_000
/**
 * The same two while the Shell page is visible: a dead tunnel is noticed
 * within 25 s. Hidden pages keep the slower pair above because browsers
 * throttle background timers.
 */
export const DEVICE_PING_VISIBLE_MS = 10_000
export const DEVICE_IDLE_VISIBLE_MS = 25_000

/** Each side rekeys its sending direction after 1 GiB or 1 hour. */
export const REKEY_AFTER_BYTES = 1_073_741_824
export const REKEY_AFTER_MS = 3_600_000

/** Pairing: delay between starting connections to successive relays. */
export const PAIR_RELAY_STAGGER_MS = 300
/** The Host user has this long to allow or deny a pairing. */
export const PAIR_APPROVAL_TIMEOUT_MS = 300_000
/** The Device must send its first frame this soon after the upgrade. */
export const DEVICE_FIRST_FRAME_TIMEOUT_MS = 2_000

/** WebSocket close codes (protocol §6). */
export const CloseCode = {
  PROTOCOL: 4400,
  BAD_CREDENTIAL: 4401,
  REFUSED: 4403,
  HOST_OFFLINE: 4404,
  TIMEOUT: 4408,
  REPLACED: 4409,
  PAIR_SUPERSEDED: 4410,
  OVER_LIMIT: 4413,
  RATE_LIMITED: 4429,
  DRAINING: 4503,
} as const

export type CloseCodeValue = (typeof CloseCode)[keyof typeof CloseCode]

// ---------------------------------------------------------------------------
// Small validation helpers shared by the parsers in this library.

export type JsonObject = Record<string, unknown>

export function isObject(value: unknown): value is JsonObject {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

export function parseJsonText(text: string): unknown {
  try {
    return JSON.parse(text)
  } catch {
    throw new ProtoError("bad_json")
  }
}

export function expectObject(value: unknown, what: string): JsonObject {
  if (!isObject(value)) throw new ProtoError("bad_message", `${what}: object`)
  return value
}

export function expectString(obj: JsonObject, key: string): string {
  const v = obj[key]
  if (typeof v !== "string") {
    throw new ProtoError("bad_message", `"${key}" must be a string`)
  }
  return v
}

/** A non-negative safe integer. */
export function expectUint(obj: JsonObject, key: string): number {
  const v = obj[key]
  if (typeof v !== "number" || !Number.isSafeInteger(v) || v < 0) {
    throw new ProtoError("bad_message", `"${key}" must be an unsigned integer`)
  }
  return v
}

export function expectStringArray(obj: JsonObject, key: string): string[] {
  const v = obj[key]
  if (!Array.isArray(v) || !v.every((x) => typeof x === "string")) {
    throw new ProtoError("bad_message", `"${key}" must be a string array`)
  }
  return v as string[]
}

// ---------------------------------------------------------------------------
// Relay HTTP surface.

export type RelayAuthKind = "access-key" | "srn"

/** `GET /v1`. Clients decide by `features`, never by `version`. */
export interface V1Info {
  protocol: number
  features: string[]
  auth: RelayAuthKind
  version: string
}

export function parseV1Info(json: unknown): V1Info {
  const o = expectObject(json, "/v1")
  const auth = expectString(o, "auth")
  if (auth !== "access-key" && auth !== "srn") {
    throw new ProtoError("bad_message", "unknown auth kind")
  }
  return {
    protocol: expectUint(o, "protocol"),
    features: expectStringArray(o, "features"),
    auth,
    version: expectString(o, "version"),
  }
}

/** `<origin>/v1` for a normalized relay origin. */
export function relayInfoUrl(relayOrigin: string): string {
  return `${relayOrigin}/v1`
}

/** `wss://<relay>/v1/connect/<hostId>` for a normalized relay origin. */
export function deviceConnectUrl(relayOrigin: string, hostId: string): string {
  if (!isHostId(hostId)) throw new ProtoError("bad_message", "hostId")
  return `${originToWebSocketBase(relayOrigin)}/v1/connect/${hostId}`
}

// ---------------------------------------------------------------------------
// Device ↔ relay text frames (protocol §5).

export interface DevicePairHello {
  t: "pair"
  v: 1
  /** b64u of the 32-byte gate. */
  gate: string
}

export interface DeviceResumeHello {
  t: "resume"
  v: 1
  tag: string
  /** b64u of the 32-byte device token T. */
  token: string
}

export type DeviceHello = DevicePairHello | DeviceResumeHello

export interface DeviceAccepted {
  t: "accepted"
  connId: string
}

export function pairHello(gate: Uint8Array): DevicePairHello {
  if (gate.length !== 32) throw new ProtoError("bad_key", "gate")
  return { t: "pair", v: 1, gate: b64uEncode(gate) }
}

export function resumeHello(tag: string, token: Uint8Array): DeviceResumeHello {
  if (token.length !== 32) throw new ProtoError("bad_key", "device token")
  return { t: "resume", v: 1, tag, token: b64uEncode(token) }
}

/** Serializes with a fixed key order (the same bytes the Rust side writes). */
export function serializeDeviceHello(hello: DeviceHello): string {
  if (hello.t === "pair") {
    return JSON.stringify({ t: "pair", v: 1, gate: hello.gate })
  }
  return JSON.stringify({
    t: "resume",
    v: 1,
    tag: hello.tag,
    token: hello.token,
  })
}

export function parseDeviceHello(text: string): DeviceHello {
  const o = expectObject(parseJsonText(text), "device hello")
  if (o.v !== 1) throw new ProtoError("bad_message", "version")
  if (o.t === "pair") {
    const gate = expectString(o, "gate")
    b64uDecodeLen(gate, 32)
    return { t: "pair", v: 1, gate }
  }
  if (o.t === "resume") {
    const token = expectString(o, "token")
    b64uDecodeLen(token, 32)
    return { t: "resume", v: 1, tag: expectString(o, "tag"), token }
  }
  throw new ProtoError("bad_message", "unknown device hello")
}

/**
 * The only text frame a relay sends a Device. The connection id is the
 * relay's 16-byte random id (22 b64u characters) and goes into the Noise
 * prologue verbatim.
 */
export function parseDeviceAccepted(text: string): DeviceAccepted {
  const o = expectObject(parseJsonText(text), "relay frame")
  if (o.t !== "accepted") {
    throw new ProtoError("bad_message", "expected accepted")
  }
  const connId = expectString(o, "connId")
  b64uDecodeLen(connId, 16)
  return { t: "accepted", connId }
}

export function serializeDeviceAccepted(connId: string): string {
  return JSON.stringify({ t: "accepted", connId })
}

// ---------------------------------------------------------------------------
// Noise handshake payloads (protocol §9.2), UTF-8 JSON.

export interface Msg1Pair {
  proto: number[]
  name: string
  ua: string
  /** b64u(SHA-256(T)). */
  tokenHash: string
}

export interface Msg1Resume {
  proto: number[]
  tag: string
}

export interface Msg2 {
  proto: number
  hostVersion: string
  buildId: string
  hostName: string
  caps: string[]
  /** b64u Ed25519 identity public key of the Host (32 bytes). */
  hostPk: string
  /**
   * b64u Ed25519 signature (64 bytes) by `hostPk` over the Host's Noise
   * static key; see `verifyNoiseBinding`.
   */
  noiseSig: string
}

export function serializeMsg1Pair(m: Msg1Pair): string {
  return JSON.stringify({
    proto: m.proto,
    name: m.name,
    ua: m.ua,
    tokenHash: m.tokenHash,
  })
}

export function serializeMsg1Resume(m: Msg1Resume): string {
  return JSON.stringify({ proto: m.proto, tag: m.tag })
}

export function serializeMsg2(m: Msg2): string {
  return JSON.stringify({
    proto: m.proto,
    hostVersion: m.hostVersion,
    buildId: m.buildId,
    hostName: m.hostName,
    caps: m.caps,
    hostPk: m.hostPk,
    noiseSig: m.noiseSig,
  })
}

function expectProtoList(o: JsonObject): number[] {
  const p = o.proto
  if (
    !Array.isArray(p) ||
    !p.every((x) => typeof x === "number" && Number.isSafeInteger(x))
  ) {
    throw new ProtoError("bad_message", `"proto" must be an integer array`)
  }
  return p as number[]
}

export function parseMsg1Pair(text: string): Msg1Pair {
  const o = expectObject(parseJsonText(text), "msg1")
  const tokenHash = expectString(o, "tokenHash")
  b64uDecodeLen(tokenHash, 32)
  return {
    proto: expectProtoList(o),
    name: expectString(o, "name"),
    ua: expectString(o, "ua"),
    tokenHash,
  }
}

export function parseMsg1Resume(text: string): Msg1Resume {
  const o = expectObject(parseJsonText(text), "msg1")
  return { proto: expectProtoList(o), tag: expectString(o, "tag") }
}

/**
 * Host → Device msg2; the Host must answer protocol version 1. `hostPk` and
 * `noiseSig` are required and must have the right lengths; checking them
 * against the expected host id is the caller's job (`verifyNoiseBinding`).
 */
export function parseMsg2(text: string): Msg2 {
  const o = expectObject(parseJsonText(text), "msg2")
  const proto = expectUint(o, "proto")
  if (proto !== PROTOCOL_VERSION) {
    throw new ProtoError("bad_message", "unsupported tunnel protocol")
  }
  const caps = o.caps === undefined ? [] : expectStringArray(o, "caps")
  const hostPk = expectString(o, "hostPk")
  b64uDecodeLen(hostPk, 32)
  const noiseSig = expectString(o, "noiseSig")
  b64uDecodeLen(noiseSig, 64)
  return {
    proto,
    hostVersion: expectString(o, "hostVersion"),
    buildId: expectString(o, "buildId"),
    hostName: expectString(o, "hostName"),
    caps,
    hostPk,
    noiseSig,
  }
}
