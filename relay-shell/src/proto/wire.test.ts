// @vitest-environment node

import { describe, expect, it } from "vitest"

import { b64uEncode } from "./bytes.ts"
import { ProtoError } from "./errors.ts"
import {
  CloseCode,
  CONN_WINDOW,
  deviceConnectUrl,
  MAX_FRAME_PAYLOAD,
  MAX_FRAME_PLAINTEXT,
  MAX_NOISE_MESSAGE,
  pairHello,
  parseDeviceAccepted,
  parseDeviceHello,
  parseMsg1Pair,
  parseMsg1Resume,
  parseMsg2,
  parseV1Info,
  resumeHello,
  serializeDeviceHello,
  serializeMsg1Pair,
  serializeMsg1Resume,
  serializeMsg2,
  SHELL_UPLOAD_MAX_FILE,
  STREAM_WINDOW,
  SW_MAX_REQUEST_BODY,
} from "./wire.ts"

describe("constants", () => {
  it("match the protocol document", () => {
    expect(SW_MAX_REQUEST_BODY).toBe(100 * 1024 * 1024)
    expect(SHELL_UPLOAD_MAX_FILE).toBe(512 * 1024 * 1024)
    expect(MAX_NOISE_MESSAGE - 16).toBe(MAX_FRAME_PLAINTEXT)
    expect(MAX_FRAME_PLAINTEXT - 10).toBe(MAX_FRAME_PAYLOAD)
    expect(STREAM_WINDOW).toBe(256 * 1024)
    expect(CONN_WINDOW).toBe(4 * 1024 * 1024)
    expect(CloseCode.PAIR_SUPERSEDED).toBe(4410)
    expect(CloseCode.DRAINING).toBe(4503)
  })
})

describe("device ↔ relay frames", () => {
  it("serializes hellos with a fixed key order", () => {
    const gate = new Uint8Array(32).fill(1)
    const pair = serializeDeviceHello(pairHello(gate))
    expect(pair).toBe(`{"t":"pair","v":1,"gate":"${b64uEncode(gate)}"}`)
    expect(parseDeviceHello(pair)).toEqual(pairHello(gate))
    const token = new Uint8Array(32).fill(2)
    const tokenB64 = b64uEncode(token)
    const expected = `{"t":"resume","v":1,"tag":"tag-1","token":"${tokenB64}"}`
    const resume = serializeDeviceHello(resumeHello("tag-1", token))
    expect(resume).toBe(expected)
    expect(parseDeviceHello(resume)).toEqual(resumeHello("tag-1", token))
    expect(() => pairHello(new Uint8Array(31))).toThrow(ProtoError)
  })

  it("parses accepted and rejects anything else", () => {
    const connId = "uLw_sXQLXL_ccFW4K3VcVQ"
    const text = `{"t":"accepted","connId":"${connId}"}`
    expect(parseDeviceAccepted(text)).toEqual({ t: "accepted", connId })
    expect(() => parseDeviceAccepted(`{"t":"error"}`)).toThrow(ProtoError)
    const badConnId = `{"t":"accepted","connId":"x"}`
    expect(() => parseDeviceAccepted(badConnId)).toThrow(ProtoError)
    expect(() => parseDeviceAccepted("nope")).toThrow(ProtoError)
  })

  it("builds the device connect URL", () => {
    const hostId = "fvyrmqvxe2yeialcpsu7xlbs6u"
    const secure = deviceConnectUrl("https://relay.example.com", hostId)
    expect(secure).toBe(`wss://relay.example.com/v1/connect/${hostId}`)
    const plain = deviceConnectUrl("http://10.0.0.5:7600", hostId)
    expect(plain).toBe(`ws://10.0.0.5:7600/v1/connect/${hostId}`)
    expect(() => deviceConnectUrl("https://a.example", "x")).toThrow(ProtoError)
  })

  it("parses GET /v1", () => {
    const info = parseV1Info({
      protocol: 1,
      features: ["access-key", "shell", "drain"],
      auth: "access-key",
      version: "0.1.0",
      extra: true,
    })
    expect(info.features).toContain("shell")
    expect(() => parseV1Info({ ...info, auth: "other" })).toThrow(ProtoError)
    expect(() => parseV1Info([])).toThrow(ProtoError)
  })
})

describe("handshake payloads", () => {
  it("round-trips msg1 and msg2", () => {
    const pair = {
      proto: [1],
      name: "Pixel",
      ua: "UA",
      tokenHash: b64uEncode(new Uint8Array(32)),
    }
    expect(parseMsg1Pair(serializeMsg1Pair(pair))).toEqual(pair)
    const resume = { proto: [1], tag: "t" }
    expect(parseMsg1Resume(serializeMsg1Resume(resume))).toEqual(resume)
    const msg2 = {
      proto: 1,
      hostVersion: "0.56.0",
      buildId: "b",
      hostName: "box",
      caps: [],
    }
    expect(parseMsg2(serializeMsg2(msg2))).toEqual(msg2)
  })

  it("rejects an unsupported tunnel version and bad token hashes", () => {
    const msg2 = `{"proto":2,"hostVersion":"x","buildId":"b","hostName":"h"}`
    expect(() => parseMsg2(msg2)).toThrow(ProtoError)
    const msg1 = `{"proto":[1],"name":"n","ua":"u","tokenHash":"short"}`
    expect(() => parseMsg1Pair(msg1)).toThrow(ProtoError)
  })
})
