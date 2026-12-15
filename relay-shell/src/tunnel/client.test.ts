// @vitest-environment node

import { afterEach, beforeEach, describe, expect, it } from "vitest"

import { b64uDecode, b64uEncode, randomBytes } from "../proto/bytes.ts"
import { ctrlFrame, Op, parseCtrl } from "../proto/frame.ts"
import { generateX25519, type X25519KeyPair } from "../proto/keys.ts"
import {
  pairingGate,
  pairingPsk,
  sasCode,
  tokenHash,
  type ParsedPairingLink,
} from "../proto/pairing.ts"
import type { NoisePattern } from "../proto/noise.ts"
import { createMemoryBackend, setKvBackend } from "../store/db.ts"
import {
  getDeviceKey,
  loadHost,
  resetDeviceKeyCache,
  type HostRecord,
} from "../store/devices.ts"
import {
  clientTimings,
  pair,
  PairingError,
  resume,
  ResumeError,
  type Tunnel,
} from "./client.ts"
import { closeCodeToError, setWebSocketFactory } from "./connect.ts"
import {
  deferred,
  FakeWebSocket,
  HostPeer,
  hostHandshake,
  TEST_HOST_ID,
  type HostHandshake,
} from "./test-support.ts"

const RELAY_A = { id: "srn", url: "https://relay-a.example" }
const RELAY_B = { id: "own-1", url: "https://relay-b.example" }

type Hello = Record<string, unknown>

let sockets: FakeWebSocket[] = []
let relay: (ws: FakeWebSocket, hello: Hello) => void = () => undefined
const savedTimings = { ...clientTimings }
const tunnels: Tunnel[] = []

beforeEach(() => {
  setKvBackend(createMemoryBackend())
  resetDeviceKeyCache()
  sockets = []
  relay = () => undefined
  setWebSocketFactory((url) => {
    const ws = new FakeWebSocket(url)
    sockets.push(ws)
    ws.server.onText = (text) => relay(ws, JSON.parse(text) as Hello)
    ws.server.open()
    return ws
  })
  clientTimings.staggerMs = 200
  clientTimings.tunnel = { pingIntervalMs: 3_600_000 }
})

afterEach(() => {
  for (const t of tunnels.splice(0)) t.abort(1000, "")
  Object.assign(clientTimings, savedTimings)
  setWebSocketFactory(null)
  setKvBackend(null)
  resetDeviceKeyCache()
})

interface Accepted extends HostHandshake {
  peer: HostPeer
}

/** The relay accepts the Device; the Host answers the Noise handshake. */
async function accept(
  ws: FakeWebSocket,
  opts: {
    pattern: NoisePattern
    staticKey: X25519KeyPair
    psk?: Uint8Array
  }
): Promise<Accepted> {
  const connId = b64uEncode(randomBytes(16))
  const peer = new HostPeer(ws.server)
  ws.server.sendText(JSON.stringify({ t: "accepted", connId }))
  const hs = await hostHandshake(peer, { ...opts, connId })
  return { ...hs, peer }
}

/** Another connection won the pairing secret: no msg2, close 4410. */
function supersede(ws: FakeWebSocket): void {
  const peer = new HostPeer(ws.server)
  ws.server.sendText(
    JSON.stringify({ t: "accepted", connId: b64uEncode(randomBytes(16)) })
  )
  void peer.rawNext().then(() => ws.server.close(4410, "pair_superseded"))
}

interface TestHost {
  staticKey: X25519KeyPair
  secret: Uint8Array
  link: ParsedPairingLink
}

async function testHost(
  relays = [RELAY_A, RELAY_B],
  expiresIn = 300
): Promise<TestHost> {
  const staticKey = await generateX25519()
  const secret = randomBytes(32)
  return {
    staticKey,
    secret,
    link: {
      shellOrigin: RELAY_A.url,
      payload: {
        v: 1,
        hostId: TEST_HOST_ID,
        hostNoisePk: b64uEncode(staticKey.publicKey),
        s: b64uEncode(secret),
        relays,
        name: "Studio",
        exp: Math.floor(Date.now() / 1000) + expiresIn,
      },
    },
  }
}

const READY = ctrlFrame({
  t: "ready",
  hostVersion: "0.56.1",
  buildId: "build-2",
  hostName: "Studio 2",
})

const noSas = () => undefined

describe("pair", () => {
  it("pairs, shows the SAS and stores the host", async () => {
    const h = await testHost()
    const psk = await pairingPsk(h.secret)
    const gate = b64uEncode(await pairingGate(h.secret))
    const hellos: Hello[] = []
    const hostSide = deferred<Accepted>()
    relay = (ws, hello) => {
      hellos.push(hello)
      accept(ws, { pattern: "IKpsk1", staticKey: h.staticKey, psk }).then(
        async (a) => {
          await a.peer.send(ctrlFrame({ t: "pair.pending" }))
          hostSide.resolve(a)
        },
        hostSide.reject
      )
    }
    const sas = deferred<string>()
    const pairing = pair(h.link, {
      deviceName: "Test phone",
      onSas: sas.resolve,
    })

    const shown = await sas.promise
    const host = await hostSide.promise
    expect(shown).toMatch(/^\d{6}$/)
    expect(shown).toBe(await sasCode(host.handshakeHash))
    expect(hellos).toEqual([{ t: "pair", v: 1, gate }])
    expect(host.msg1).toMatchObject({ proto: [1], name: "Test phone" })

    await host.peer.send(
      ctrlFrame({ t: "pair.ok", tag: "tag-1", relays: [RELAY_A] })
    )
    await host.peer.send(READY)
    const { record, tunnel } = await pairing
    tunnels.push(tunnel)

    // The first relay accepted at once, so no second attempt started.
    expect(sockets).toHaveLength(1)
    expect(record).toMatchObject({
      hostId: TEST_HOST_ID,
      hostNoisePk: h.link.payload.hostNoisePk,
      hostName: "Studio 2",
      tag: "tag-1",
      relays: [RELAY_A],
    })
    expect(await tokenHash(b64uDecode(record.token))).toBe(host.msg1.tokenHash)
    expect(await loadHost()).toEqual(record)
    expect(host.remoteStatic).toEqual((await getDeviceKey()).publicKey)
    expect([tunnel.hostVersion, tunnel.buildId, tunnel.hostName]).toEqual([
      "0.56.1",
      "build-2",
      "Studio 2",
    ])
    expect(tunnel.isReady).toBe(true)
  })

  it("drops a 4410 attempt and pairs via the next relay", async () => {
    const h = await testHost()
    const psk = await pairingPsk(h.secret)
    const hostSide = deferred<Accepted>()
    relay = (ws) => {
      if (ws.relayHost === "relay-a.example") {
        supersede(ws)
        return
      }
      accept(ws, { pattern: "IKpsk1", staticKey: h.staticKey, psk }).then(
        async (a) => {
          await a.peer.send(ctrlFrame({ t: "pair.pending" }))
          hostSide.resolve(a)
        },
        hostSide.reject
      )
    }
    const pairing = pair(h.link, { deviceName: "Phone", onSas: noSas })
    const host = await hostSide.promise
    await host.peer.send(
      ctrlFrame({ t: "pair.ok", tag: "tag-2", relays: [RELAY_A, RELAY_B] })
    )
    await host.peer.send(READY)
    const { record, tunnel } = await pairing
    tunnels.push(tunnel)
    expect(sockets.map((s) => s.relayHost)).toEqual([
      "relay-a.example",
      "relay-b.example",
    ])
    expect(record.relays).toEqual([RELAY_A, RELAY_B])
  })

  it("reports superseded when the only attempt loses", async () => {
    const h = await testHost([RELAY_A])
    relay = (ws) => supersede(ws)
    const err = await pair(h.link, { deviceName: "Phone", onSas: noSas }).catch(
      (e: unknown) => e
    )
    expect(err).toBeInstanceOf(PairingError)
    expect(err).toMatchObject({ code: "superseded", closeCode: 4410 })
  })

  it.each([
    ["denied", "denied"],
    ["timeout", "timeout"],
  ] as const)("rejects when the Host answers %s", async (reason, code) => {
    const h = await testHost([RELAY_A])
    const psk = await pairingPsk(h.secret)
    relay = (ws) => {
      void accept(ws, {
        pattern: "IKpsk1",
        staticKey: h.staticKey,
        psk,
      }).then(async (a) => {
        await a.peer.send(ctrlFrame({ t: "pair.pending" }))
        await a.peer.send(ctrlFrame({ t: "pair.denied", reason }))
      })
    }
    const err = await pair(h.link, { deviceName: "Phone", onSas: noSas }).catch(
      (e: unknown) => e
    )
    expect(err).toBeInstanceOf(PairingError)
    expect(err).toMatchObject({ code })
    expect(await loadHost()).toBeNull()
  })

  it.each([
    [4401, "gate_rejected"],
    [4404, "host_offline"],
    [4429, "unreachable"],
  ] as const)("maps relay close %i to %s", async (closeCode, code) => {
    const h = await testHost([RELAY_A])
    relay = (ws) => ws.server.close(closeCode, "")
    const err = await pair(h.link, { deviceName: "Phone", onSas: noSas }).catch(
      (e: unknown) => e
    )
    expect(err).toMatchObject({ code, closeCode })
  })

  it("refuses an expired link without connecting", async () => {
    const h = await testHost([RELAY_A], -10)
    const err = await pair(h.link, { deviceName: "Phone", onSas: noSas }).catch(
      (e: unknown) => e
    )
    expect(err).toMatchObject({ code: "expired" })
    expect(sockets).toHaveLength(0)
  })

  it("rejects with the abort reason while waiting for approval", async () => {
    const h = await testHost([RELAY_A])
    const psk = await pairingPsk(h.secret)
    const hostSide = deferred<Accepted>()
    relay = (ws) => {
      accept(ws, { pattern: "IKpsk1", staticKey: h.staticKey, psk }).then(
        async (a) => {
          await a.peer.send(ctrlFrame({ t: "pair.pending" }))
          hostSide.resolve(a)
        },
        hostSide.reject
      )
    }
    const controller = new AbortController()
    const sas = deferred<string>()
    const pairing = pair(h.link, {
      deviceName: "Phone",
      onSas: sas.resolve,
      signal: controller.signal,
    }).catch((e: unknown) => e)
    await sas.promise
    const host = await hostSide.promise
    controller.abort()
    expect(await pairing).toBe(controller.signal.reason)
    // The Host hears `bye` before the close.
    const bye = await host.peer.next()
    expect(bye.op).toBe(Op.CTRL)
    expect(parseCtrl(bye.payload)).toEqual({ t: "bye", reason: "shutdown" })
    expect((await host.peer.waitClosed()).code).toBe(1000)
  })
})

describe("resume", () => {
  async function storedRecord(
    h: TestHost,
    relays = [RELAY_A]
  ): Promise<HostRecord> {
    return {
      hostId: TEST_HOST_ID,
      hostNoisePk: h.link.payload.hostNoisePk,
      hostName: "Studio",
      tag: "tag-1",
      token: b64uEncode(randomBytes(32)),
      relays,
      pairedAt: 1,
    }
  }

  it("resumes with IK and waits for ready", async () => {
    const h = await testHost()
    const record = await storedRecord(h)
    const hellos: Hello[] = []
    const hostSide = deferred<Accepted>()
    relay = (ws, hello) => {
      hellos.push(hello)
      accept(ws, { pattern: "IK", staticKey: h.staticKey }).then(async (a) => {
        await a.peer.send(READY)
        hostSide.resolve(a)
      }, hostSide.reject)
    }
    const tunnel = await resume(record)
    tunnels.push(tunnel)
    const host = await hostSide.promise
    expect(hellos).toEqual([
      { t: "resume", v: 1, tag: "tag-1", token: record.token },
    ])
    expect(host.msg1).toEqual({ proto: [1], tag: "tag-1" })
    expect(host.remoteStatic).toEqual((await getDeviceKey()).publicKey)
    expect([tunnel.hostVersion, tunnel.hostName]).toEqual([
      "0.56.1",
      "Studio 2",
    ])
  })

  it("reports unknown_device when the relay refuses the device", async () => {
    const h = await testHost()
    relay = (ws) => ws.server.close(4403, "unknown_device")
    const err = await resume(await storedRecord(h)).catch((e: unknown) => e)
    expect(err).toBeInstanceOf(ResumeError)
    expect(err).toMatchObject({ code: "unknown_device", closeCode: 4403 })
  })

  it("reports unknown_device when the Host answers auth.fail", async () => {
    const h = await testHost()
    relay = (ws) => {
      void accept(ws, { pattern: "IK", staticKey: h.staticKey }).then(
        async (a) => {
          await a.peer.send(
            ctrlFrame({ t: "auth.fail", reason: "unknown_device" })
          )
          a.peer.close(4403, "unknown_device")
        }
      )
    }
    const err = await resume(await storedRecord(h)).catch((e: unknown) => e)
    expect(err).toMatchObject({ code: "unknown_device", fromHost: true })
  })

  it("does not blame the device when a relay is unreachable", async () => {
    const h = await testHost()
    relay = (ws) =>
      ws.server.close(ws.relayHost === "relay-a.example" ? 4403 : 1006, "")
    const err = await resume(await storedRecord(h, [RELAY_A, RELAY_B])).catch(
      (e: unknown) => e
    )
    expect(sockets).toHaveLength(2)
    expect(err).toMatchObject({ code: "unreachable" })
  })
})

describe("closeCodeToError", () => {
  it.each([
    [4400, "protocol"],
    [4401, "credential"],
    [4403, "unknown_device"],
    [4404, "host_offline"],
    [4408, "timeout"],
    [4410, "superseded"],
    [4413, "over_limit"],
    [4429, "rate_limited"],
    [4503, "draining"],
    [1006, "unreachable"],
  ] as const)("maps %i to %s", (code, expected) => {
    expect(closeCodeToError(code)).toBe(expected)
  })
})
