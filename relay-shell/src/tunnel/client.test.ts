// @vitest-environment node

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { b64uDecode, b64uEncode, randomBytes } from "../proto/bytes.ts"
import { ctrlFrame, Op, parseCtrl, pongFrame } from "../proto/frame.ts"
import {
  generateEd25519,
  generateX25519,
  type X25519KeyPair,
} from "../proto/keys.ts"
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
  saveHost,
  type HostRecord,
} from "../store/devices.ts"
import {
  clientTimings,
  directoryRelays,
  pair,
  PairingError,
  probe,
  resetClientState,
  resume,
  ResumeError,
  setPageVisible,
  type Tunnel,
} from "./client.ts"
import { closeCodeToError, setWebSocketFactory } from "./connect.ts"
import {
  deferred,
  FakeWebSocket,
  HostPeer,
  hostHandshake,
  nextCtrl,
  sleep,
  TEST_HOST_ID,
  testMsg2,
  type CloseState,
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
  clientTimings.tunnel = {
    pingIntervalMs: 3_600_000,
    visiblePingIntervalMs: 3_600_000,
  }
  resetClientState()
})

afterEach(() => {
  for (const t of tunnels.splice(0)) t.abort(1000, "")
  Object.assign(clientTimings, savedTimings)
  setWebSocketFactory(null)
  setKvBackend(null)
  resetDeviceKeyCache()
  resetClientState()
  vi.unstubAllGlobals()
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
    msg2?: Record<string, unknown>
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

function storedRecord(h: TestHost, relays = [RELAY_A]): HostRecord {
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
    expect(host.remoteStatic).toEqual(
      (await getDeviceKey(TEST_HOST_ID)).publicKey
    )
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
    [4429, "rate_limited"],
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

  describe("over another computer's pairing", () => {
    const OTHER: HostRecord = {
      hostId: "bbbbbbbbbbbbbbbbbbbbbbbbba",
      hostNoisePk: "pk",
      hostName: "Laptop",
      tag: "tag-9",
      token: "token",
      relays: [RELAY_B],
      pairedAt: 1,
    }

    async function approvedHost(h: TestHost) {
      const psk = await pairingPsk(h.secret)
      const hostSide = deferred<Accepted>()
      relay = (ws) => {
        accept(ws, { pattern: "IKpsk1", staticKey: h.staticKey, psk }).then(
          async (a) => {
            await a.peer.send(ctrlFrame({ t: "pair.pending" }))
            await a.peer.send(
              ctrlFrame({ t: "pair.ok", tag: "tag-1", relays: [RELAY_A] })
            )
            hostSide.resolve(a)
          },
          hostSide.reject
        )
      }
      return hostSide.promise
    }

    it("replaces the agreed one and reports it before `ready`", async () => {
      await saveHost(OTHER)
      const otherKey = await getDeviceKey(OTHER.hostId)
      const h = await testHost([RELAY_A])
      const hostSide = approvedHost(h)
      const onReplaced = vi.fn()
      const pairing = pair(h.link, {
        deviceName: "Phone",
        onSas: noSas,
        replaces: { hostId: OTHER.hostId, tag: OTHER.tag },
        onReplaced,
      }).catch((e: unknown) => e)
      // The connection drops after `pair.ok`, before `ready`.
      const host = await hostSide
      await vi.waitFor(() => expect(onReplaced).toHaveBeenCalledWith(OTHER))
      host.peer.close(1000, "")
      expect(await pairing).toBeInstanceOf(PairingError)
      expect(await loadHost()).toMatchObject({
        hostId: TEST_HOST_ID,
        tag: "tag-1",
      })
      // The new computer got a key of its own; the replaced one's is gone.
      expect(host.remoteStatic).not.toEqual(otherKey.publicKey)
      expect(host.remoteStatic).toEqual(
        (await getDeviceKey(TEST_HOST_ID)).publicKey
      )
      await vi.waitFor(async () => {
        resetDeviceKeyCache()
        const again = await getDeviceKey(OTHER.hostId)
        expect(again.publicKey).not.toEqual(otherKey.publicKey)
      })
    })

    it("asks again for one stored meanwhile and keeps it on no", async () => {
      await saveHost(OTHER)
      const h = await testHost([RELAY_A])
      void approvedHost(h)
      const confirmReplace = vi.fn(async () => false)
      const onReplaced = vi.fn()
      const err = await pair(h.link, {
        deviceName: "Phone",
        onSas: noSas,
        replaces: null,
        confirmReplace,
        onReplaced,
      }).catch((e: unknown) => e)
      expect(confirmReplace).toHaveBeenCalledWith(OTHER)
      expect(err).toBeInstanceOf(PairingError)
      expect(onReplaced).not.toHaveBeenCalled()
      expect(await loadHost()).toEqual(OTHER)
    })
  })

  describe("host identity in msg2", () => {
    /** A Host that would go on: the Device must not get that far. */
    async function acceptPending(
      ws: FakeWebSocket,
      opts: Parameters<typeof accept>[1]
    ): Promise<Accepted> {
      const a = await accept(ws, opts)
      await a.peer.send(ctrlFrame({ t: "pair.pending" }))
      return a
    }

    async function pairWithMsg2(
      h: TestHost,
      msg2: Record<string, unknown>
    ): Promise<{ err: unknown; sasShown: boolean; peer: HostPeer }> {
      const psk = await pairingPsk(h.secret)
      const hostSide = deferred<Accepted>()
      relay = (ws) => {
        acceptPending(ws, {
          pattern: "IKpsk1",
          staticKey: h.staticKey,
          psk,
          msg2,
        }).then(hostSide.resolve, hostSide.reject)
      }
      let sasShown = false
      const err = await pair(h.link, {
        deviceName: "Phone",
        onSas: () => {
          sasShown = true
        },
      }).catch((e: unknown) => e)
      return { err, sasShown, peer: (await hostSide.promise).peer }
    }

    it("refuses an identity that is not the link's hostId", async () => {
      const h = await testHost([RELAY_A])
      const other = await generateEd25519()
      const msg2 = await testMsg2(h.staticKey.publicKey, other)
      const { err, sasShown, peer } = await pairWithMsg2(h, msg2)
      expect(err).toBeInstanceOf(PairingError)
      expect(err).toMatchObject({ code: "host_identity" })
      expect(sasShown).toBe(false)
      expect(await loadHost()).toBeNull()
      expect((await peer.waitClosed()).code).toBe(4400)
    })

    it("refuses a signature over another Noise key", async () => {
      const h = await testHost([RELAY_A])
      const otherNoise = await generateX25519()
      const msg2 = await testMsg2(otherNoise.publicKey)
      const { err, sasShown } = await pairWithMsg2(h, msg2)
      expect(err).toMatchObject({ code: "host_identity" })
      expect(sasShown).toBe(false)
      expect(await loadHost()).toBeNull()
    })

    it("refuses a signature that does not verify", async () => {
      const h = await testHost([RELAY_A])
      const msg2 = await testMsg2(h.staticKey.publicKey)
      msg2.noiseSig = b64uEncode(randomBytes(64))
      const { err, sasShown } = await pairWithMsg2(h, msg2)
      expect(err).toMatchObject({ code: "host_identity" })
      expect(sasShown).toBe(false)
    })

    it("checks the identity against the stored record on resume", async () => {
      const h = await testHost()
      const other = await generateEd25519()
      const msg2 = await testMsg2(h.staticKey.publicKey, other)
      relay = (ws) => {
        void accept(ws, { pattern: "IK", staticKey: h.staticKey, msg2 })
      }
      const err = await resume(storedRecord(h)).catch((e: unknown) => e)
      expect(err).toBeInstanceOf(ResumeError)
      expect(err).toMatchObject({ code: "protocol" })
    })
  })
})

describe("resume", () => {
  it("resumes with IK and waits for ready", async () => {
    const h = await testHost()
    const record = storedRecord(h)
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
    expect(host.remoteStatic).toEqual(
      (await getDeviceKey(TEST_HOST_ID)).publicKey
    )
    expect([tunnel.hostVersion, tunnel.hostName]).toEqual([
      "0.56.1",
      "Studio 2",
    ])
  })

  it("reports unknown_device when the relay refuses the device", async () => {
    const h = await testHost()
    relay = (ws) => ws.server.close(4403, "unknown_device")
    const err = await resume(storedRecord(h)).catch((e: unknown) => e)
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
    const err = await resume(storedRecord(h)).catch((e: unknown) => e)
    expect(err).toMatchObject({ code: "unknown_device", fromHost: true })
  })

  it("does not blame the device when a relay is unreachable", async () => {
    const h = await testHost()
    relay = (ws) =>
      ws.server.close(ws.relayHost === "relay-a.example" ? 4403 : 1006, "")
    const err = await resume(storedRecord(h, [RELAY_A, RELAY_B])).catch(
      (e: unknown) => e
    )
    expect(sockets).toHaveLength(2)
    // relay-a has the Host but not this device in its list: a limit there.
    expect(err).toMatchObject({ code: "over_limit", closeCode: 4403 })
  })

  /** relay-a answers `code`; relay-b does not have the Host (4404). */
  async function resumeWith(code: number): Promise<unknown> {
    const h = await testHost()
    relay = (ws) =>
      ws.server.close(ws.relayHost === "relay-a.example" ? code : 4404, "")
    return resume(storedRecord(h, [RELAY_A, RELAY_B])).catch((e: unknown) => e)
  }

  it("puts the Host's relay's answer before another's offline", async () => {
    expect(await resumeWith(4413)).toMatchObject({
      code: "over_limit",
      closeCode: 4413,
    })
    expect(await resumeWith(4429)).toMatchObject({
      code: "rate_limited",
      closeCode: 4429,
    })
    // A device the Host's relay leaves out of its list (its quota there).
    expect(await resumeWith(4403)).toMatchObject({
      code: "over_limit",
      closeCode: 4403,
    })
  })

  it("still says offline when no relay has the Host", async () => {
    expect(await resumeWith(4404)).toMatchObject({ code: "host_offline" })
    // A draining relay is not the Host's answer.
    expect(await resumeWith(4503)).toMatchObject({ code: "host_offline" })
  })

  it("reports a limit when every relay is over it", async () => {
    const h = await testHost()
    relay = (ws) => ws.server.close(4413, "over_limit")
    const err = await resume(storedRecord(h)).catch((e: unknown) => e)
    expect(err).toMatchObject({ code: "over_limit", closeCode: 4413 })
  })
})

/** Resumes through a Host that answers on every relay; returns both ends. */
async function connected(
  h: TestHost
): Promise<{ tunnel: Tunnel; peer: HostPeer }> {
  const hostSide = deferred<Accepted>()
  relay = (ws) => {
    accept(ws, { pattern: "IK", staticKey: h.staticKey }).then(async (a) => {
      await a.peer.send(READY)
      hostSide.resolve(a)
    }, hostSide.reject)
  }
  const tunnel = await resume(storedRecord(h))
  tunnels.push(tunnel)
  const { peer } = await hostSide.promise
  // Sent right after `ready`.
  expect(await nextCtrl(peer)).toEqual({ t: "presence", visible: true })
  return { tunnel, peer }
}

describe("liveness", () => {
  beforeEach(() => {
    clientTimings.tunnel = { ...clientTimings.tunnel, probeTimeoutMs: 100 }
  })

  it("reports visibility and probes when the page comes back", async () => {
    const { tunnel, peer } = await connected(await testHost())
    const closed = deferred<CloseState>()
    tunnel.onclose = closed.resolve
    setPageVisible(false)
    expect(await nextCtrl(peer)).toEqual({ t: "presence", visible: false })
    setPageVisible(false)
    setPageVisible(true)
    expect(await nextCtrl(peer)).toEqual({ t: "presence", visible: true })
    expect((await peer.next()).op).toBe(Op.PING)
    // The Host stays silent: the tunnel closes so its owner reconnects now
    // rather than after the idle timeout.
    expect((await closed.promise).code).toBe(4408)
  })

  it("keeps a tunnel that answers the probe", async () => {
    const { tunnel, peer } = await connected(await testHost())
    probe()
    const ping = await peer.next()
    expect(ping.op).toBe(Op.PING)
    await peer.send(pongFrame(ping))
    await sleep(250)
    expect(tunnel.isReady).toBe(true)
  })

  it("cancels the probe when the page is hidden again", async () => {
    const { tunnel } = await connected(await testHost())
    setPageVisible(false)
    setPageVisible(true)
    setPageVisible(false)
    await sleep(250)
    expect(tunnel.isReady).toBe(true)
  })

  it("caps host-offline retries for a while after a drop", async () => {
    clientTimings.dropRetryWindowMs = 400
    const h = await testHost()
    const { tunnel, peer } = await connected(h)
    const closed = deferred<CloseState>()
    tunnel.onclose = closed.resolve
    peer.close(1001, "going away")
    await closed.promise

    relay = (ws) => ws.server.close(4404, "host_offline")
    const offline = await resume(storedRecord(h)).catch((e: unknown) => e)
    expect(offline).toMatchObject({ code: "host_offline", retryCapMs: 5_000 })
    relay = (ws) => ws.server.close(1006, "")
    const unreachable = await resume(storedRecord(h)).catch((e: unknown) => e)
    expect(unreachable).toMatchObject({ code: "unreachable", retryCapMs: null })

    await sleep(450)
    relay = (ws) => ws.server.close(4404, "host_offline")
    const later = await resume(storedRecord(h)).catch((e: unknown) => e)
    expect(later).toMatchObject({ code: "host_offline", retryCapMs: null })
  })

  it("does not cap retries after the owner closed the tunnel", async () => {
    const h = await testHost()
    const { tunnel } = await connected(h)
    tunnel.close()
    relay = (ws) => ws.server.close(4404, "host_offline")
    const err = await resume(storedRecord(h)).catch((e: unknown) => e)
    expect(err).toMatchObject({ code: "host_offline", retryCapMs: null })
  })
})

describe("relay directory", () => {
  const PARENT = "relay.example.com"
  const PAGE_HOST = `${TEST_HOST_ID}.cn.${PARENT}`
  const PAGE_ORIGIN = `https://${PAGE_HOST}`
  const LISTED = { id: "srn-cn-1", url: `https://cn-1.${PARENT}` }

  interface DirNode {
    id: string
    url: string
  }

  function node(id: string): DirNode {
    return { id, url: `https://${id}.${PARENT}` }
  }

  function directory(regions: [string, DirNode[]][]): unknown {
    return {
      v: 1,
      rev: 1,
      regions: regions.map(([id, nodes]) => ({
        id,
        name: id,
        api: "https://example.com",
        shellDomain: `${id}.${PARENT}`,
        nodes,
      })),
    }
  }

  function stubDirectory(doc: unknown, status = 200) {
    const fetchMock = vi.fn((url: string) => {
      void url
      return Promise.resolve(new Response(JSON.stringify(doc), { status }))
    })
    vi.stubGlobal("fetch", fetchMock)
    return fetchMock
  }

  /** The Host is reachable on `host` only; every other relay says 4404. */
  function hostOnlyOn(h: TestHost, host: string): void {
    relay = (ws) => {
      if (ws.relayHost !== host) {
        ws.server.close(4404, "host_offline")
        return
      }
      void accept(ws, { pattern: "IK", staticKey: h.staticKey }).then(
        async (a) => {
          await a.peer.send(READY)
        }
      )
    }
  }

  function tried(): string[] {
    return sockets.map((s) => s.relayHost)
  }

  it("tries the unlisted nodes in batches, own region first", async () => {
    const h = await testHost()
    const fetchMock = stubDirectory(
      directory([
        ["jp", [node("jp-1"), node("jp-2"), node("jp-3")]],
        ["cn", [node("cn-1"), node("cn-2"), node("cn-3"), node("cn-4")]],
      ])
    )
    hostOnlyOn(h, `jp-2.${PARENT}`)
    const tunnel = await resume(storedRecord(h, [LISTED]), {
      pageOrigin: PAGE_ORIGIN,
    })
    tunnels.push(tunnel)
    expect(tunnel.isReady).toBe(true)
    expect(fetchMock).toHaveBeenCalledTimes(1)
    expect(fetchMock.mock.calls[0][0]).toBe(`${PAGE_ORIGIN}/__relay/regions`)
    // cn-1 was the stored relay; the first batch (4) fails; the second
    // finds the Host on its first node and stops there.
    const expected = ["cn-1", "cn-2", "cn-3", "cn-4", "jp-1", "jp-2"]
    expect(tried()).toEqual(expected.map((id) => `${id}.${PARENT}`))
  })

  it("asks at most once a minute", async () => {
    const h = await testHost()
    const fetchMock = stubDirectory(
      directory([["cn", [node("cn-1"), node("cn-2")]]])
    )
    relay = (ws) => ws.server.close(4404, "host_offline")
    const opts = { pageOrigin: PAGE_ORIGIN }
    const err = await resume(storedRecord(h, [LISTED]), opts).catch(
      (e: unknown) => e
    )
    expect(err).toMatchObject({ code: "host_offline" })
    expect(tried()).toEqual([`cn-1.${PARENT}`, `cn-2.${PARENT}`])
    await resume(storedRecord(h, [LISTED]), opts).catch(() => undefined)
    expect(fetchMock).toHaveBeenCalledTimes(1)
    expect(sockets).toHaveLength(3)
  })

  it("does not look when every relay refuses the device", async () => {
    const h = await testHost()
    const fetchMock = stubDirectory(directory([["cn", [node("cn-2")]]]))
    relay = (ws) => ws.server.close(4403, "unknown_device")
    const err = await resume(storedRecord(h, [LISTED, RELAY_B]), {
      pageOrigin: PAGE_ORIGIN,
    }).catch((e: unknown) => e)
    expect(err).toMatchObject({ code: "unknown_device" })
    expect(fetchMock).not.toHaveBeenCalled()
  })

  it("does not look when the Host answers auth.fail", async () => {
    const h = await testHost()
    const fetchMock = stubDirectory(directory([["cn", [node("cn-2")]]]))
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
    const err = await resume(storedRecord(h, [LISTED]), {
      pageOrigin: PAGE_ORIGIN,
    }).catch((e: unknown) => e)
    expect(err).toMatchObject({ code: "unknown_device", fromHost: true })
    expect(fetchMock).not.toHaveBeenCalled()
  })

  it("looks when an own relay refuses and a node says offline", async () => {
    const h = await testHost()
    const fetchMock = stubDirectory(
      directory([["cn", [node("cn-1"), node("cn-2")]]])
    )
    const hostRelay = `cn-2.${PARENT}`
    relay = (ws) => {
      if (ws.relayHost === "relay-b.example") {
        ws.server.close(4403, "unknown_device")
        return
      }
      if (ws.relayHost !== hostRelay) {
        ws.server.close(4404, "host_offline")
        return
      }
      void accept(ws, { pattern: "IK", staticKey: h.staticKey }).then(
        async (a) => {
          await a.peer.send(READY)
        }
      )
    }
    const tunnel = await resume(storedRecord(h, [RELAY_B, LISTED]), {
      pageOrigin: PAGE_ORIGIN,
    })
    tunnels.push(tunnel)
    expect(fetchMock).toHaveBeenCalledTimes(1)
    expect(tried()).toEqual(["relay-b.example", `cn-1.${PARENT}`, hostRelay])
  })

  it("does not look while the page is hidden", async () => {
    const h = await testHost()
    const fetchMock = stubDirectory(directory([["cn", [node("cn-2")]]]))
    relay = (ws) => ws.server.close(4404, "host_offline")
    setPageVisible(false)
    const err = await resume(storedRecord(h, [LISTED]), {
      pageOrigin: PAGE_ORIGIN,
    }).catch((e: unknown) => e)
    expect(err).toMatchObject({ code: "host_offline" })
    expect(fetchMock).not.toHaveBeenCalled()
  })

  it("does not look on a page that is not a per-host page", async () => {
    const h = await testHost()
    const fetchMock = stubDirectory(directory([["cn", [node("cn-2")]]]))
    relay = (ws) => ws.server.close(4404, "host_offline")
    for (const pageOrigin of [`https://cn.${PARENT}`, undefined]) {
      const err = await resume(storedRecord(h, [LISTED]), {
        pageOrigin,
      }).catch((e: unknown) => e)
      expect(err).toMatchObject({ code: "host_offline" })
    }
    expect(fetchMock).not.toHaveBeenCalled()
  })

  it("carries on as before without a directory", async () => {
    const h = await testHost()
    const fetchMock = stubDirectory({ error: "not_found" }, 404)
    relay = (ws) => ws.server.close(4404, "host_offline")
    const err = await resume(storedRecord(h, [LISTED]), {
      pageOrigin: PAGE_ORIGIN,
    }).catch((e: unknown) => e)
    expect(err).toMatchObject({ code: "host_offline" })
    expect(fetchMock).toHaveBeenCalledTimes(1)
    expect(sockets).toHaveLength(1)
  })

  it("keeps only https nodes, whatever their domain", () => {
    const doc = directory([
      [
        "jp",
        [
          node("jp-1"),
          { id: "plain", url: `http://plain.${PARENT}` },
          { id: "ws", url: `wss://ws.${PARENT}` },
          { id: "far", url: "https://far.other.example" },
          { id: "port", url: "https://port.other.example:8443" },
          { id: "path", url: `https://path.${PARENT}/x` },
          { id: "upper", url: `https://UPPER.${PARENT}` },
          node("jp-1"),
        ],
      ],
      ["cn", [node("cn-1")]],
    ])
    expect(directoryRelays(doc, PAGE_HOST)).toEqual([
      { id: "srn-cn-1", url: `https://cn-1.${PARENT}` },
      { id: "srn-jp-1", url: `https://jp-1.${PARENT}` },
      { id: "srn-far", url: "https://far.other.example" },
      { id: "srn-port", url: "https://port.other.example:8443" },
    ])
  })

  it("takes at most 64 nodes", () => {
    const many = Array.from({ length: 70 }, (_, i) => node(`n${i}`))
    const relays = directoryRelays(directory([["jp", many]]), PAGE_HOST)
    expect(relays).toHaveLength(64)
  })

  it("puts the page's region first under any page domain", () => {
    const doc = {
      regions: [
        { shellDomain: `jp.${PARENT}`, nodes: [node("jp-1")] },
        { shellDomain: "relay.example", nodes: [node("cn-1")] },
      ],
    }
    const relays = directoryRelays(doc, `${TEST_HOST_ID}.relay.example`)
    expect(relays.map((r) => r.id)).toEqual(["srn-cn-1", "srn-jp-1"])
    expect(directoryRelays(null, PAGE_HOST)).toEqual([])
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
