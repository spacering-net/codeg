/**
 * Tunnel frames (protocol §10). Each Noise transport plaintext is exactly one
 * frame: `[u8 op][u8 flags][u32be stream][u32be len][payload][zero padding]`,
 * padded to the smallest bucket that fits so message sizes leak little.
 */
import { readU32be, u32be, utf8Decode, utf8Encode } from "./bytes.ts"
import { ProtoError } from "./errors.ts"
import {
  expectObject,
  expectString,
  expectStringArray,
  expectUint,
  isObject,
  MAX_FRAME_PAYLOAD,
  MAX_FRAME_PLAINTEXT,
  parseJsonText,
  type JsonObject,
} from "./wire.ts"

export const Op = {
  CTRL: 0x01,
  HTTP_OPEN: 0x02,
  RESP_OPEN: 0x03,
  WS_OPEN: 0x04,
  WS_ACCEPT: 0x05,
  WS_REJECT: 0x06,
  DATA: 0x07,
  WS_CLOSE: 0x08,
  RESET: 0x09,
  CREDIT: 0x0a,
  REKEY: 0x0b,
  PING: 0x0c,
  PONG: 0x0d,
} as const

export type OpCode = (typeof Op)[keyof typeof Op]

export const Flags = {
  FIN: 0x01,
  BINARY: 0x02,
} as const

const KNOWN_FLAGS = Flags.FIN | Flags.BINARY

export const FRAME_HEADER_LEN = 10

/** Plaintext sizes a frame is padded to. */
export const PAD_BUCKETS: readonly number[] = [256, 1024, 4096, 16384, 65519]

export interface Frame {
  op: OpCode
  flags: number
  stream: number
  payload: Uint8Array
}

/** Ops that live on stream 0 (everything else needs a stream id ≥ 1). */
const STREAM_ZERO_OPS: ReadonlySet<number> = new Set([
  Op.CTRL,
  Op.REKEY,
  Op.PING,
  Op.PONG,
])

const KNOWN_OPS: ReadonlySet<number> = new Set(Object.values(Op))

export function isOpCode(value: number): value is OpCode {
  return KNOWN_OPS.has(value)
}

/** Padded plaintext length for a payload of `payloadLen` bytes. */
export function paddedLength(payloadLen: number): number {
  const needed = FRAME_HEADER_LEN + payloadLen
  for (const bucket of PAD_BUCKETS) {
    if (needed <= bucket) return bucket
  }
  throw new ProtoError("too_large", `frame payload ${payloadLen} bytes`)
}

/**
 * Structural rules shared by encoder and decoder: known op, only FIN/BINARY
 * flags, stream 0 exactly for CTRL/REKEY/PING/PONG, fixed payload sizes for
 * CREDIT (4), PING/PONG (8), RESET/REKEY (0).
 */
function checkFrame(
  op: number,
  flags: number,
  stream: number,
  len: number
): void {
  if (!isOpCode(op)) throw new ProtoError("bad_frame", `unknown op ${op}`)
  if ((flags & ~KNOWN_FLAGS) !== 0) {
    throw new ProtoError("bad_frame", "unknown flags")
  }
  if (!Number.isInteger(stream) || stream < 0 || stream > 0xffffffff) {
    throw new ProtoError("bad_frame", "stream id")
  }
  if (STREAM_ZERO_OPS.has(op) !== (stream === 0)) {
    throw new ProtoError("bad_frame", "stream id for op")
  }
  const fixed = fixedPayloadLen(op)
  if (fixed !== null && len !== fixed) {
    throw new ProtoError("bad_frame", "payload size for op")
  }
}

function fixedPayloadLen(op: number): number | null {
  if (op === Op.CREDIT) return 4
  if (op === Op.PING || op === Op.PONG) return 8
  if (op === Op.RESET || op === Op.REKEY) return 0
  return null
}

export function encodeFrame(frame: Frame): Uint8Array {
  const { op, flags, stream, payload } = frame
  if (payload.length > MAX_FRAME_PAYLOAD) {
    throw new ProtoError("too_large", "frame payload over 65509 bytes")
  }
  checkFrame(op, flags, stream, payload.length)
  const out = new Uint8Array(paddedLength(payload.length))
  out[0] = op
  out[1] = flags
  out.set(u32be(stream), 2)
  out.set(u32be(payload.length), 6)
  out.set(payload, FRAME_HEADER_LEN)
  return out
}

/**
 * Decodes one frame. The plaintext must be exactly the padded size for the
 * payload length it declares; padding content is ignored. The payload is a
 * copy, so it stays valid when the caller reuses the plaintext buffer.
 */
export function decodeFrame(plaintext: Uint8Array): Frame {
  if (plaintext.length < FRAME_HEADER_LEN) {
    throw new ProtoError("bad_frame", "shorter than the header")
  }
  if (plaintext.length > MAX_FRAME_PLAINTEXT) {
    throw new ProtoError("bad_frame", "longer than 65519 bytes")
  }
  const op = plaintext[0]
  const flags = plaintext[1]
  const stream = readU32be(plaintext, 2)
  const len = readU32be(plaintext, 6)
  if (len > plaintext.length - FRAME_HEADER_LEN) {
    throw new ProtoError("bad_frame", "length beyond the plaintext")
  }
  if (plaintext.length !== paddedLength(len)) {
    throw new ProtoError("bad_frame", "plaintext is not the padded size")
  }
  checkFrame(op, flags, stream, len)
  return {
    op: op as OpCode,
    flags,
    stream,
    payload: plaintext.slice(FRAME_HEADER_LEN, FRAME_HEADER_LEN + len),
  }
}

// ---------------------------------------------------------------------------
// Fixed-size payloads.

export function creditFrame(stream: number, bytes: number): Frame {
  return { op: Op.CREDIT, flags: 0, stream, payload: u32be(bytes) }
}

export function decodeCredit(payload: Uint8Array): number {
  if (payload.length !== 4) throw new ProtoError("bad_frame", "CREDIT size")
  return readU32be(payload, 0)
}

/** PING with an 8-byte opaque value (random when omitted). */
export function pingFrame(data?: Uint8Array): Frame {
  const payload = data ? data.slice() : new Uint8Array(8)
  if (!data) crypto.getRandomValues(payload)
  if (payload.length !== 8) throw new ProtoError("bad_frame", "PING size")
  return { op: Op.PING, flags: 0, stream: 0, payload }
}

/** PONG echoing the 8 bytes of a PING. */
export function pongFrame(ping: Frame): Frame {
  if (ping.op !== Op.PING) throw new ProtoError("bad_frame", "not a PING")
  return { op: Op.PONG, flags: 0, stream: 0, payload: ping.payload.slice() }
}

export function rekeyFrame(): Frame {
  return { op: Op.REKEY, flags: 0, stream: 0, payload: new Uint8Array(0) }
}

export function resetFrame(stream: number): Frame {
  return { op: Op.RESET, flags: 0, stream, payload: new Uint8Array(0) }
}

export function dataFrame(
  stream: number,
  payload: Uint8Array,
  flags = 0
): Frame {
  return { op: Op.DATA, flags, stream, payload }
}

// ---------------------------------------------------------------------------
// JSON payloads.

export type HeaderList = [string, string][]

export interface HttpOpen {
  method: string
  path: string
  /** Without the leading `?`; may be empty. */
  query: string
  headers: HeaderList
}

export interface RespOpen {
  /** 200..599 */
  status: number
  headers: HeaderList
}

export interface WsOpen {
  path: string
  query: string
  protocols: string[]
}

export interface WsAccept {
  protocol: string | null
}

export interface WsReject {
  status: number
}

export interface WsClose {
  code: number
  reason: string
}

/** WebSocket paths the Host bridges (`WS_OPEN.path`). */
export const WS_PATHS: readonly string[] = ["/ws/events", "/ws/browser-tunnel"]

export function jsonPayload(value: unknown): Uint8Array {
  return utf8Encode(JSON.stringify(value))
}

function parsePayloadObject(payload: Uint8Array, what: string): JsonObject {
  return expectObject(parseJsonText(utf8Decode(payload)), what)
}

function isHeaderPair(pair: unknown): boolean {
  return (
    Array.isArray(pair) &&
    pair.length === 2 &&
    typeof pair[0] === "string" &&
    typeof pair[1] === "string"
  )
}

function expectHeaders(o: JsonObject): HeaderList {
  const h = o.headers
  if (!Array.isArray(h) || !h.every(isHeaderPair)) {
    throw new ProtoError("bad_message", `"headers" must be [name, value][]`)
  }
  return h as HeaderList
}

function expectU16(o: JsonObject, key: string): number {
  const v = expectUint(o, key)
  if (v > 0xffff) throw new ProtoError("bad_message", `"${key}" over u16`)
  return v
}

export function httpOpenFrame(
  stream: number,
  open: HttpOpen,
  fin: boolean
): Frame {
  return {
    op: Op.HTTP_OPEN,
    flags: fin ? Flags.FIN : 0,
    stream,
    payload: jsonPayload({
      method: open.method,
      path: open.path,
      query: open.query,
      headers: open.headers,
    }),
  }
}

export function parseHttpOpen(payload: Uint8Array): HttpOpen {
  const o = parsePayloadObject(payload, "HTTP_OPEN")
  return {
    method: expectString(o, "method"),
    path: expectString(o, "path"),
    query: expectString(o, "query"),
    headers: expectHeaders(o),
  }
}

export function respOpenFrame(
  stream: number,
  resp: RespOpen,
  fin: boolean
): Frame {
  return {
    op: Op.RESP_OPEN,
    flags: fin ? Flags.FIN : 0,
    stream,
    payload: jsonPayload({ status: resp.status, headers: resp.headers }),
  }
}

export function parseRespOpen(payload: Uint8Array): RespOpen {
  const o = parsePayloadObject(payload, "RESP_OPEN")
  const status = expectUint(o, "status")
  if (status < 200 || status > 599) {
    throw new ProtoError("bad_message", "status outside 200..599")
  }
  return { status, headers: expectHeaders(o) }
}

export function wsOpenFrame(stream: number, open: WsOpen): Frame {
  return {
    op: Op.WS_OPEN,
    flags: 0,
    stream,
    payload: jsonPayload({
      path: open.path,
      query: open.query,
      protocols: open.protocols,
    }),
  }
}

export function parseWsOpen(payload: Uint8Array): WsOpen {
  const o = parsePayloadObject(payload, "WS_OPEN")
  const path = expectString(o, "path")
  if (!WS_PATHS.includes(path)) {
    throw new ProtoError("bad_message", "WebSocket path not bridged")
  }
  return {
    path,
    query: expectString(o, "query"),
    protocols: expectStringArray(o, "protocols"),
  }
}

export function wsAcceptFrame(stream: number, accept: WsAccept): Frame {
  return {
    op: Op.WS_ACCEPT,
    flags: 0,
    stream,
    payload: jsonPayload({ protocol: accept.protocol }),
  }
}

export function parseWsAccept(payload: Uint8Array): WsAccept {
  const o = parsePayloadObject(payload, "WS_ACCEPT")
  const p = o.protocol
  if (p !== null && p !== undefined && typeof p !== "string") {
    throw new ProtoError("bad_message", `"protocol" must be a string or null`)
  }
  return { protocol: typeof p === "string" ? p : null }
}

export function wsRejectFrame(stream: number, reject: WsReject): Frame {
  return {
    op: Op.WS_REJECT,
    flags: 0,
    stream,
    payload: jsonPayload({ status: reject.status }),
  }
}

export function parseWsReject(payload: Uint8Array): WsReject {
  const o = parsePayloadObject(payload, "WS_REJECT")
  return { status: expectU16(o, "status") }
}

export function wsCloseFrame(stream: number, close: WsClose): Frame {
  return {
    op: Op.WS_CLOSE,
    flags: 0,
    stream,
    payload: jsonPayload({ code: close.code, reason: close.reason }),
  }
}

export function parseWsClose(payload: Uint8Array): WsClose {
  const o = parsePayloadObject(payload, "WS_CLOSE")
  return { code: expectU16(o, "code"), reason: expectString(o, "reason") }
}

// ---------------------------------------------------------------------------
// CTRL (protocol §10.3).

export interface LinkRelay {
  id: string
  url: string
}

export type ByeReason = "shutdown" | "revoked" | "update_host" | "update_shell"

export type CtrlMessage =
  | { t: "ready"; hostVersion: string; buildId: string; hostName: string }
  | { t: "pair.pending" }
  | { t: "pair.ok"; tag: string; relays: LinkRelay[] }
  | { t: "pair.denied"; reason: string }
  | { t: "auth.fail"; reason: string }
  | { t: "relays.update"; relays: LinkRelay[] }
  | { t: "bye"; reason: string }
  /** Device → Host: the Shell page became visible or hidden. */
  | { t: "presence"; visible: boolean }

export function expectRelays(o: JsonObject): LinkRelay[] {
  const r = o.relays
  if (!Array.isArray(r)) {
    throw new ProtoError("bad_message", `"relays" must be an array`)
  }
  return r.map((item) => {
    if (!isObject(item)) throw new ProtoError("bad_message", "relay entry")
    return { id: expectString(item, "id"), url: expectString(item, "url") }
  })
}

export function ctrlFrame(msg: CtrlMessage): Frame {
  return { op: Op.CTRL, flags: 0, stream: 0, payload: jsonPayload(msg) }
}

/**
 * Parses a CTRL payload. An unknown `t` is an error: the state machine has
 * no transition for it, and the tunnel is closed (protocol §10.2).
 */
export function parseCtrl(payload: Uint8Array): CtrlMessage {
  const o = parsePayloadObject(payload, "CTRL")
  switch (o.t) {
    case "ready":
      return {
        t: "ready",
        hostVersion: expectString(o, "hostVersion"),
        buildId: expectString(o, "buildId"),
        hostName: expectString(o, "hostName"),
      }
    case "pair.pending":
      return { t: "pair.pending" }
    case "pair.ok":
      return {
        t: "pair.ok",
        tag: expectString(o, "tag"),
        relays: expectRelays(o),
      }
    case "pair.denied":
      return { t: "pair.denied", reason: expectString(o, "reason") }
    case "auth.fail":
      return { t: "auth.fail", reason: expectString(o, "reason") }
    case "relays.update":
      return { t: "relays.update", relays: expectRelays(o) }
    case "bye":
      return { t: "bye", reason: expectString(o, "reason") }
    case "presence": {
      const visible = o.visible
      if (typeof visible !== "boolean") {
        throw new ProtoError("bad_message", `"visible" must be a boolean`)
      }
      return { t: "presence", visible }
    }
    default:
      throw new ProtoError("bad_message", "unknown CTRL message")
  }
}
