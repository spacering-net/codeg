// @vitest-environment node

import { describe, expect, it } from "vitest"

import { utf8Encode } from "./bytes.ts"
import { ProtoError } from "./errors.ts"
import {
  creditFrame,
  ctrlFrame,
  dataFrame,
  decodeCredit,
  decodeFrame,
  encodeFrame,
  Flags,
  httpOpenFrame,
  Op,
  paddedLength,
  parseCtrl,
  parseHttpOpen,
  parseRespOpen,
  parseWsAccept,
  parseWsClose,
  parseWsOpen,
  parseWsReject,
  pingFrame,
  pongFrame,
  rekeyFrame,
  resetFrame,
  respOpenFrame,
  wsAcceptFrame,
  wsCloseFrame,
  wsOpenFrame,
  wsRejectFrame,
  type CtrlMessage,
  type HttpOpen,
} from "./frame.ts"

describe("frame padding", () => {
  it.each([
    [0, 256],
    [246, 256],
    [247, 1024],
    [1014, 1024],
    [1015, 4096],
    [4086, 4096],
    [4087, 16384],
    [16374, 16384],
    [16375, 65519],
    [65509, 65519],
  ])("pads a %i-byte payload to %i bytes", (len, padded) => {
    expect(paddedLength(len)).toBe(padded)
    const payload = new Uint8Array(len).map((_, i) => i % 251)
    const encoded = encodeFrame(dataFrame(1, payload, Flags.FIN))
    expect(encoded).toHaveLength(padded)
    const decoded = decodeFrame(encoded)
    expect(decoded).toEqual({
      op: Op.DATA,
      flags: Flags.FIN,
      stream: 1,
      payload,
    })
  })

  it("rejects payloads over 65509 bytes", () => {
    const big = dataFrame(1, new Uint8Array(65510))
    expect(() => encodeFrame(big)).toThrow(ProtoError)
  })

  it("lays out the header big-endian", () => {
    const encoded = encodeFrame({
      op: Op.DATA,
      flags: Flags.FIN | Flags.BINARY,
      stream: 0x01020304,
      payload: Uint8Array.of(0xaa),
    })
    expect(Array.from(encoded.subarray(0, 11))).toEqual([
      0x07, 0x03, 0x01, 0x02, 0x03, 0x04, 0x00, 0x00, 0x00, 0x01, 0xaa,
    ])
    expect(encoded.subarray(11).every((b) => b === 0)).toBe(true)
  })
})

function raw(bytes: number[], size = 256): Uint8Array {
  const out = new Uint8Array(size)
  out.set(bytes)
  return out
}

const BAD_FRAMES: [string, Uint8Array][] = [
  ["too short", new Uint8Array(9)],
  ["too long", new Uint8Array(65520)],
  ["unknown op 0", raw([0x00, 0, 0, 0, 0, 1])],
  ["unknown op 0x0e", raw([0x0e, 0, 0, 0, 0, 1])],
  ["unknown flag", raw([0x07, 0x04, 0, 0, 0, 1])],
  ["len past the end", raw([0x07, 0, 0, 0, 0, 1, 0, 0, 0x00, 0xf7])],
  ["DATA on stream 0", raw([0x07, 0, 0, 0, 0, 0])],
  ["CTRL on stream 1", raw([0x01, 0, 0, 0, 0, 1])],
  ["CREDIT of 3 bytes", raw([0x0a, 0, 0, 0, 0, 1, 0, 0, 0, 3])],
  ["PING of 0 bytes", raw([0x0c, 0, 0, 0, 0, 0])],
  ["RESET with payload", raw([0x09, 0, 0, 0, 0, 1, 0, 0, 0, 1])],
]

describe("frame decoding errors", () => {
  it.each(BAD_FRAMES)("rejects %s", (_, bytes) => {
    expect(() => decodeFrame(bytes)).toThrow(ProtoError)
  })

  it("accepts a length that exactly fills the plaintext", () => {
    const bytes = raw([0x07, 0, 0, 0, 0, 1, 0, 0, 0x00, 0xf6])
    expect(decodeFrame(bytes).payload).toHaveLength(246)
  })

  it("ignores padding content", () => {
    const encoded = encodeFrame(dataFrame(3, Uint8Array.of(1, 2)))
    encoded.fill(0xee, 12)
    expect(decodeFrame(encoded).payload).toEqual(Uint8Array.of(1, 2))
  })

  it("requires the exact padded size for the declared length", () => {
    const encoded = encodeFrame(dataFrame(3, Uint8Array.of(1, 2, 3)))
    // Unpadded, one byte short of the bucket, and padded to a larger bucket.
    for (const size of [13, 255, 1024]) {
      const bytes = new Uint8Array(size)
      bytes.set(encoded.subarray(0, Math.min(size, encoded.length)))
      expect(() => decodeFrame(bytes)).toThrow(ProtoError)
    }
    // 246 bytes fit the 256 bucket, so a 1024-byte plaintext cannot carry it.
    const shrunk = encodeFrame(dataFrame(3, new Uint8Array(247)))
    shrunk.set(Uint8Array.of(0, 0, 0, 246), 6)
    expect(() => decodeFrame(shrunk)).toThrow(ProtoError)
    shrunk.set(Uint8Array.of(0, 0, 0, 247), 6)
    expect(decodeFrame(shrunk).payload).toHaveLength(247)
  })
})

describe("fixed payload helpers", () => {
  it("encodes CREDIT as u32be", () => {
    const frame = creditFrame(5, 262144)
    expect(Array.from(frame.payload)).toEqual([0, 4, 0, 0])
    expect(decodeCredit(decodeFrame(encodeFrame(frame)).payload)).toBe(262144)
  })

  it("echoes PING into PONG", () => {
    const ping = pingFrame()
    expect(ping.payload).toHaveLength(8)
    const pong = pongFrame(decodeFrame(encodeFrame(ping)))
    expect(pong.op).toBe(Op.PONG)
    expect(pong.payload).toEqual(ping.payload)
    expect(() => pingFrame(new Uint8Array(7))).toThrow(ProtoError)
  })

  it("builds REKEY and RESET frames", () => {
    expect(decodeFrame(encodeFrame(rekeyFrame())).op).toBe(Op.REKEY)
    expect(decodeFrame(encodeFrame(resetFrame(9))).stream).toBe(9)
  })
})

describe("JSON payloads", () => {
  it("round-trips the stream-opening messages", () => {
    const open: HttpOpen = {
      method: "POST",
      path: "/api/x",
      query: "a=1",
      headers: [["content-type", "application/json"]],
    }
    const http = httpOpenFrame(1, open, false)
    expect(http.flags).toBe(0)
    expect(parseHttpOpen(http.payload)).toEqual(open)
    const resp = respOpenFrame(1, { status: 204, headers: [] }, true)
    expect(resp.flags).toBe(Flags.FIN)
    expect(parseRespOpen(resp.payload)).toEqual({ status: 204, headers: [] })
    const ws = wsOpenFrame(3, {
      path: "/ws/events",
      query: "",
      protocols: ["codeg-events"],
    })
    expect(parseWsOpen(ws.payload).protocols).toEqual(["codeg-events"])
    const accept = wsAcceptFrame(3, { protocol: null })
    expect(parseWsAccept(accept.payload)).toEqual({ protocol: null })
    const reject = wsRejectFrame(3, { status: 403 })
    expect(parseWsReject(reject.payload)).toEqual({ status: 403 })
    const close = wsCloseFrame(3, { code: 1000, reason: "bye" })
    expect(parseWsClose(close.payload)).toEqual({ code: 1000, reason: "bye" })
  })

  it("rejects malformed payloads", () => {
    const cases: [(payload: Uint8Array) => unknown, string][] = [
      [parseRespOpen, `{"status":101,"headers":[]}`],
      [parseRespOpen, `{"status":200,"headers":[["a"]]}`],
      [parseWsOpen, `{"path":"/api/x","query":"","protocols":[]}`],
      [parseWsClose, `{"code":70000,"reason":""}`],
      [parseWsAccept, `{"protocol":1}`],
      [parseHttpOpen, `{"method":"GET","path":"/","headers":[]}`],
      [parseHttpOpen, `not json`],
    ]
    for (const [parse, json] of cases) {
      expect(() => parse(utf8Encode(json))).toThrow(ProtoError)
    }
    expect(() => parseHttpOpen(Uint8Array.of(0xff))).toThrow(ProtoError)
  })
})

describe("CTRL", () => {
  const messages: CtrlMessage[] = [
    { t: "ready", hostVersion: "0.56.0", buildId: "b1", hostName: "box" },
    { t: "pair.pending" },
    {
      t: "pair.ok",
      tag: "2dfiHnBl_KBcw-BeWVy_hg",
      relays: [{ id: "1", url: "https://relay.example.com" }],
    },
    { t: "pair.denied", reason: "timeout" },
    { t: "auth.fail", reason: "unknown_device" },
    { t: "relays.update", relays: [] },
    { t: "bye", reason: "revoked" },
    { t: "presence", visible: true },
    { t: "presence", visible: false },
  ]

  it.each(messages)("round-trips $t", (msg) => {
    const frame = decodeFrame(encodeFrame(ctrlFrame(msg)))
    expect(frame.op).toBe(Op.CTRL)
    expect(frame.stream).toBe(0)
    expect(parseCtrl(frame.payload)).toEqual(msg)
  })

  it("rejects unknown and incomplete messages", () => {
    expect(() => parseCtrl(utf8Encode(`{"t":"nope"}`))).toThrow(ProtoError)
    expect(() => parseCtrl(utf8Encode(`{"t":"ready"}`))).toThrow(ProtoError)
    expect(() => parseCtrl(utf8Encode(`[]`))).toThrow(ProtoError)
    const presence = (text: string) => () => parseCtrl(utf8Encode(text))
    expect(presence(`{"t":"presence"}`)).toThrow(ProtoError)
    expect(presence(`{"t":"presence","visible":1}`)).toThrow(ProtoError)
    expect(presence(`{"t":"presence","visible":"true"}`)).toThrow(ProtoError)
  })
})
