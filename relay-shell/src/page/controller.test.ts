// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { AppBridge } from "../app-bridge/bridge.ts"
import type { Translate } from "../i18n/index.ts"
import { b64uEncode } from "../proto/bytes.ts"
import { buildPairingLink } from "../proto/pairing.ts"
import { createMemoryBackend, setKvBackend } from "../store/db.ts"
import { loadHost, saveHost, type HostRecord } from "../store/devices.ts"
import { markPushResync, pushResyncMark } from "../store/push-resync.ts"
import { fakeChannel } from "../testing/fake-port.ts"
import type {
  Ctrl,
  PairOptions,
  Tunnel,
  TunnelRequest,
  TunnelResponse,
} from "../tunnel/client.ts"
import type { Action, Banner, Screen, ShellView } from "../ui/view.ts"
import type { ControllerEnv } from "./controller.ts"
import { MANIFEST_URL } from "./install.ts"
import { codegAppLink } from "./pairing-link.ts"
import type { PortLike, SwFetchMessage } from "../sw/protocol.ts"
import type { SwLinkHandlers } from "./sw-link.ts"

const tunnelMocks = vi.hoisted(() => ({
  pair: vi.fn(),
  resume: vi.fn(),
  setPageVisible: vi.fn(),
  probe: vi.fn(),
}))
vi.mock("../tunnel/client.ts", () => tunnelMocks)

const bridgeMocks = vi.hoisted(() => ({ announceTunnelReady: vi.fn() }))
vi.mock("../app-bridge/bridge.ts", async (importActual) => {
  const actual = await importActual<typeof import("../app-bridge/bridge.ts")>()
  return { ...actual, announceTunnelReady: bridgeMocks.announceTunnelReady }
})

const swMocks = vi.hoisted(() => ({
  update: vi.fn(),
  unsubscribePush: vi.fn(),
  handlers: null as SwLinkHandlers | null,
}))
vi.mock("./sw-link.ts", async (importActual) => {
  const actual = await importActual<typeof import("./sw-link.ts")>()
  class FakeSwLink {
    constructor(handlers: SwLinkHandlers) {
      swMocks.handlers = handlers
    }
    static supported(): boolean {
      return true
    }
    async start() {
      return "ok" as const
    }
    async hello() {
      return { owner: true }
    }
    async claim() {
      return { kind: "ok" as const, gen: 1 }
    }
    hostBuild(): void {}
    update(): Promise<void> {
      return swMocks.update() as Promise<void>
    }
    unsubscribePush(): Promise<void> {
      return swMocks.unsubscribePush() as Promise<void>
    }
  }
  return { ...actual, SwLink: FakeSwLink }
})

const controllerModule = await import("./controller.ts")
const { HOST_OFFLINE_HINT_MS, ShellController } = controllerModule

const RECORD: HostRecord = {
  hostId: "fvyrmqvxe2yeialcpsu7xlbs6u",
  hostNoisePk: "pk",
  hostName: "Studio",
  tag: "tag-1",
  token: "token",
  relays: [{ id: "srn", url: "https://relay-a.example" }],
  pairedAt: 1_700_000_000_000,
}

/** Another computer than the stored one. */
const OTHER_HOST = "bbbbbbbbbbbbbbbbbbbbbbbbba"

/** A `#pair=…` fragment for `hostId`, valid for 5 minutes. */
function pairingFragment(hostId: string, name = "Laptop"): string {
  const link = buildPairingLink("https://relay-a.example", {
    v: 1,
    hostId,
    hostNoisePk: b64uEncode(new Uint8Array(32)),
    s: b64uEncode(new Uint8Array(32).fill(1)),
    relays: [{ id: "own-1", url: "https://relay-a.example" }],
    name,
    exp: Math.floor(Date.now() / 1000) + 300,
  })
  return link.slice(link.indexOf("#"))
}

interface FakeTunnel {
  hostVersion: string
  hostName: string
  buildId: string
  onclose: ((info: { code: number; reason: string }) => void) | null
  oncontrol: ((msg: Ctrl) => void) | null
  close(): void
  fetch(req: TunnelRequest): Promise<TunnelResponse>
}

function fakeTunnel(buildId = "build-1"): FakeTunnel {
  return {
    hostVersion: "1.0.0",
    hostName: RECORD.hostName,
    buildId,
    onclose: null,
    oncontrol: null,
    close: vi.fn(),
    fetch: vi.fn(async () => {
      throw new Error("no fetch expected")
    }),
  }
}

class FakeView {
  screens: Screen[] = []
  frames: HTMLIFrameElement[] = []
  banner: Banner | null = null

  show(screen: Screen): void {
    this.screens.push(screen)
  }
  /** What covers the frame while its App starts. */
  cover: Screen | null = null
  progress = 0

  showApp(frame: HTMLIFrameElement, cover: Screen | null = null): void {
    if (!frame.isConnected) document.body.append(frame)
    if (!this.frames.includes(frame)) this.frames.push(frame)
    this.cover = cover
  }
  revealApp(): void {
    this.cover = null
  }
  setOpeningProgress(bytes: number): void {
    this.progress = bytes
  }
  clearApp(): void {
    this.cover = null
  }
  setBanner(banner: Banner | null): void {
    this.banner = banner
  }

  last(): Screen | undefined {
    return this.screens.at(-1)
  }
  /** The last screen, which must be of `kind`. */
  current<K extends Screen["kind"]>(kind: K): Extract<Screen, { kind: K }> {
    const screen = this.last()
    if (screen?.kind !== kind) {
      throw new Error(`Expected ${kind}, got ${screen?.kind ?? "nothing"}`)
    }
    return screen as Extract<Screen, { kind: K }>
  }
  action(label: string): Action {
    const screen = this.last()
    if (screen?.kind !== "error") throw new Error("No error screen")
    const found = screen.actions.find((a) => a.label === label)
    if (!found) throw new Error(`No action ${label}`)
    return found
  }
}

const t = ((key: string) => key) as unknown as Translate

function startController(env: Partial<ControllerEnv> = {}) {
  const view = new FakeView()
  const reload = vi.fn()
  const copyText = vi.fn<(text: string) => Promise<boolean>>(async () => true)
  const controller = new ShellController(view as unknown as ShellView, t, {
    reload,
    hostname: () => "relay-a.example",
    cryptoSupported: async () => true,
    offersInstall: () => false,
    copyText,
    storagePersistent: async () => true,
    listenPushResync: () => {},
    ...env,
  })
  return { view, reload, copyText, started: controller.start() }
}

/** The App in `frame` says hello (§12). */
function appHello(frame: HTMLIFrameElement): void {
  const event = new Event("message")
  Object.defineProperties(event, {
    source: { value: frame.contentWindow },
    origin: { value: location.origin },
    data: { value: { type: "codeg-relay-hello", v: 1 } },
    ports: { value: [fakeChannel().port1] },
  })
  window.dispatchEvent(event)
}

beforeEach(async () => {
  setKvBackend(createMemoryBackend())
  await saveHost(RECORD)
  sessionStorage.clear()
  history.replaceState(null, "", "/")
  tunnelMocks.resume.mockReset()
  tunnelMocks.pair.mockReset()
  tunnelMocks.setPageVisible.mockReset()
  tunnelMocks.probe.mockReset()
  swMocks.update.mockReset()
  swMocks.update.mockResolvedValue(undefined)
  swMocks.unsubscribePush.mockReset()
  swMocks.unsubscribePush.mockResolvedValue(undefined)
  swMocks.handlers = null
  bridgeMocks.announceTunnelReady.mockReset()
  const manifest = document.createElement("link")
  manifest.rel = "manifest"
  manifest.href = MANIFEST_URL
  const title = document.createElement("meta")
  title.name = "apple-mobile-web-app-title"
  title.content = "Codeg"
  document.head.replaceChildren(manifest, title)
})

afterEach(() => {
  setKvBackend(null)
  document.body.replaceChildren()
  document.head.replaceChildren()
  Reflect.deleteProperty(navigator, "storage")
  vi.restoreAllMocks()
})

/** Starts with the stored pairing and waits for the App frame. */
async function running() {
  const tunnel = fakeTunnel()
  tunnelMocks.resume.mockResolvedValueOnce(tunnel as unknown as Tunnel)
  const shell = startController()
  await shell.started
  await vi.waitFor(() => expect(shell.view.frames).toHaveLength(1))
  return { ...shell, tunnel }
}

describe("App frame", () => {
  it("may use the microphone, for voice input", async () => {
    const { view } = await running()
    const allowed = view.frames[0]!.getAttribute("allow")!.split("; ")
    expect(allowed).toContain("microphone")
  })
})

describe("App frame while it starts", () => {
  it("covers a new frame until its App says hello", async () => {
    const { view } = await running()
    expect(view.cover).toMatchObject({ kind: "opening" })
    appHello(view.frames[0]!)
    expect(view.cover).toBeNull()
  })

  it("shows a frame that loaded without a hello a moment later", async () => {
    const { view } = await running()
    vi.useFakeTimers()
    try {
      view.frames[0]!.dispatchEvent(new Event("load"))
      vi.advanceTimersByTime(2_999)
      expect(view.cover).toMatchObject({ kind: "opening" })
      vi.advanceTimersByTime(1)
      expect(view.cover).toBeNull()
    } finally {
      vi.useRealTimers()
    }
  })

  it("counts what arrived for the App until it starts", async () => {
    const { view, tunnel } = await running()
    tunnel.fetch = vi.fn(async () => ({
      status: 200,
      headers: [],
      body: new ReadableStream<Uint8Array>({
        start(c) {
          c.enqueue(new Uint8Array(1_500))
          c.close()
        },
      }),
    }))
    const sent: unknown[] = []
    const port: PortLike = {
      onmessage: null,
      postMessage: (m: unknown) => sent.push(m),
    }
    const fetch: SwFetchMessage = {
      type: "fetch",
      v: 1,
      gen: 1,
      method: "GET",
      path: "/",
      query: "",
      headers: [],
      body: "none",
      bytes: null,
    }
    const pull = () =>
      port.onmessage?.(new MessageEvent("message", { data: { type: "pull" } }))
    swMocks.handlers!.onFetch(fetch, port as unknown as MessagePort)
    await vi.waitFor(() => expect(sent).toHaveLength(1))
    pull()
    await vi.waitFor(() => expect(view.progress).toBe(1_500))

    // Once the App started, nothing more is counted.
    appHello(view.frames[0]!)
    swMocks.handlers!.onFetch(fetch, port as unknown as MessagePort)
    await vi.waitFor(() => expect(sent).toHaveLength(3))
    pull()
    await vi.waitFor(() => expect(sent).toHaveLength(4))
    expect(view.progress).toBe(1_500)
  })
})

describe("App frame after a reconnection", () => {
  it("replaces a frame whose App never started", async () => {
    const { view, tunnel } = await running()
    const first = view.frames[0]!
    tunnelMocks.resume.mockResolvedValueOnce(fakeTunnel())
    tunnel.onclose?.({ code: 1006, reason: "" })
    await vi.waitFor(() => expect(view.frames).toHaveLength(2))
    expect(first.isConnected).toBe(false)
  })

  it("keeps a frame whose App said hello", async () => {
    const { view, tunnel } = await running()
    appHello(view.frames[0]!)
    const next = fakeTunnel()
    tunnelMocks.resume.mockResolvedValueOnce(next)
    tunnel.onclose?.({ code: 1006, reason: "" })
    await vi.waitFor(() => expect(tunnelMocks.resume).toHaveBeenCalledTimes(2))
    await vi.waitFor(() => expect(next.onclose).not.toBeNull())
    expect(view.frames).toHaveLength(1)
    expect(view.frames[0]!.isConnected).toBe(true)
  })
})

describe("tunnel ready", () => {
  it("tells the App at once, first and after every reconnection", async () => {
    const { tunnel } = await running()
    expect(bridgeMocks.announceTunnelReady).toHaveBeenCalledTimes(1)
    const next = fakeTunnel()
    tunnelMocks.resume.mockResolvedValueOnce(next)
    tunnel.onclose?.({ code: 1006, reason: "" })
    await vi.waitFor(() =>
      expect(bridgeMocks.announceTunnelReady).toHaveBeenCalledTimes(2)
    )
  })

  it("reports a push subscription the worker saw change", async () => {
    await markPushResync()
    const tunnel = fakeTunnel()
    tunnel.fetch = vi.fn(async () => ({
      status: 200,
      headers: [] as [string, string][],
      body: new Response('{"subscribed":false}').body,
    }))
    tunnelMocks.resume.mockResolvedValueOnce(tunnel as unknown as Tunnel)
    const { started } = startController()
    await started
    await vi.waitFor(() =>
      expect(tunnel.fetch).toHaveBeenCalledWith(
        expect.objectContaining({ path: "/api/push_get_status" })
      )
    )
    // Push is off for this device: nothing more to do, the mark is gone.
    await vi.waitFor(async () => expect(await pushResyncMark()).toBeNull())
  })
})

describe("hidden page", () => {
  let visibility: DocumentVisibilityState = "visible"

  beforeEach(() => {
    visibility = "visible"
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => visibility,
    })
  })

  afterEach(() => {
    Reflect.deleteProperty(document, "visibilityState")
    vi.useRealTimers()
  })

  function show(): void {
    visibility = "visible"
    document.dispatchEvent(new Event("visibilitychange"))
  }

  it("does not retry while hidden, and retries at once when shown", async () => {
    vi.useFakeTimers()
    visibility = "hidden"
    tunnelMocks.resume.mockRejectedValue({ code: "host_offline" })
    const { view, started } = startController()
    await started
    await vi.waitFor(() =>
      expect(view.last()).toMatchObject({
        kind: "error",
        error: "host_offline",
        retrying: true,
      })
    )
    await vi.advanceTimersByTimeAsync(10 * 60_000)
    expect(tunnelMocks.resume).toHaveBeenCalledTimes(1)
    tunnelMocks.resume.mockResolvedValueOnce(fakeTunnel())
    show()
    await vi.waitFor(() => expect(view.frames).toHaveLength(1))
    expect(tunnelMocks.resume).toHaveBeenCalledTimes(2)
  })

  /** A running Shell whose push report first finds the computer busy. */
  async function busyPushReport() {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] })
    await markPushResync()
    const tunnel = fakeTunnel()
    // 503 once; then an answer without a subscription, which ends it.
    tunnel.fetch = vi.fn(async () => ({
      status: 200,
      headers: [] as [string, string][],
      body: null,
    }))
    vi.mocked(tunnel.fetch).mockResolvedValueOnce({
      status: 503,
      headers: [],
      body: null,
    })
    tunnelMocks.resume.mockResolvedValueOnce(tunnel as unknown as Tunnel)
    const shell = startController()
    await shell.started
    await vi.waitFor(() => expect(tunnel.fetch).toHaveBeenCalledTimes(1))
    return { ...shell, tunnel }
  }

  it("retries a push report the computer did not answer", async () => {
    const { tunnel } = await busyPushReport()
    expect(await pushResyncMark()).not.toBeNull()
    // The first retry comes after 30 s ± 20 %.
    await vi.advanceTimersByTimeAsync(20_000)
    expect(tunnel.fetch).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(20_000)
    expect(tunnel.fetch).toHaveBeenCalledTimes(2)
    await vi.waitFor(async () => expect(await pushResyncMark()).toBeNull())
  })

  it("holds that retry while the page is hidden", async () => {
    const { tunnel } = await busyPushReport()
    visibility = "hidden"
    document.dispatchEvent(new Event("visibilitychange"))
    await vi.advanceTimersByTimeAsync(15 * 60_000)
    expect(tunnel.fetch).toHaveBeenCalledTimes(1)
    show()
    // Shown again: the next delay (1 min ± 20 %), not at once.
    expect(tunnel.fetch).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(80_000)
    expect(tunnel.fetch).toHaveBeenCalledTimes(2)
  })

  it("holds that retry until the tunnel is back", async () => {
    const { tunnel } = await busyPushReport()
    tunnelMocks.resume.mockReturnValueOnce(new Promise(() => {}))
    tunnel.onclose?.({ code: 1006, reason: "" })
    await vi.advanceTimersByTimeAsync(15 * 60_000)
    expect(tunnel.fetch).toHaveBeenCalledTimes(1)
  })

  it("reconnects a lost tunnel once shown again", async () => {
    const { view, tunnel } = await running()
    visibility = "hidden"
    tunnel.onclose?.({ code: 1006, reason: "" })
    expect(view.banner?.text).toBe("banner.reconnecting")
    await Promise.resolve()
    expect(tunnelMocks.resume).toHaveBeenCalledTimes(1)
    const next = fakeTunnel()
    tunnelMocks.resume.mockResolvedValueOnce(next)
    show()
    await vi.waitFor(() => expect(next.onclose).not.toBeNull())
    expect(tunnelMocks.resume).toHaveBeenCalledTimes(2)
  })
})

describe("over a limit", () => {
  it("says so and keeps retrying", async () => {
    tunnelMocks.resume.mockRejectedValue({ code: "over_limit" })
    const { view, started } = startController()
    await started
    await vi.waitFor(() =>
      expect(view.last()).toMatchObject({
        kind: "error",
        error: "over_limit",
        retrying: true,
        note: null,
      })
    )
    // Stops the retries before the next test.
    view.action("action.forget").onClick()
    await vi.waitFor(() => expect(view.last()?.kind).toBe("landing"))
  })
})

describe("browser storage", () => {
  it("warns on the landing screen when pairings cannot be kept", async () => {
    setKvBackend(createMemoryBackend())
    const { view, started } = startController({
      storagePersistent: async () => false,
    })
    await started
    expect(view.current("landing").storageVolatile).toBe(true)
  })

  it("warns before pairing", async () => {
    history.replaceState(null, "", `/${pairingFragment(RECORD.hostId)}`)
    const { view, started } = startController({
      storagePersistent: async () => false,
    })
    await started
    expect(view.current("pair-form").storageVolatile).toBe(true)
  })

  it("does not warn where storage works", async () => {
    setKvBackend(createMemoryBackend())
    const { view, started } = startController()
    await started
    expect(view.current("landing").storageVolatile).toBe(false)
  })

  it("explains Safari's 7 days on the landing screen of an iOS tab", async () => {
    setKvBackend(createMemoryBackend())
    const ios = startController({ offersInstall: () => true })
    await ios.started
    expect(ios.view.current("landing").install).toBe(true)
    const other = startController({ offersInstall: () => false })
    await other.started
    expect(other.view.current("landing").install).toBe(false)
  })
})

describe("forget", () => {
  async function failed() {
    tunnelMocks.resume.mockRejectedValueOnce({ code: "protocol" })
    const shell = startController()
    await shell.started
    await vi.waitFor(() => expect(shell.view.last()?.kind).toBe("error"))
    return shell
  }

  it("forgets the pairing this tab holds", async () => {
    const { view } = await failed()
    view.action("action.forget").onClick()
    await vi.waitFor(() => expect(view.last()?.kind).toBe("landing"))
    expect(await loadHost()).toBeNull()
    expect(swMocks.unsubscribePush).toHaveBeenCalledTimes(1)
  })

  it("leaves a pairing another tab made since", async () => {
    const { view } = await failed()
    const repaired = { ...RECORD, tag: "tag-2", hostName: "Studio 2" }
    await saveHost(repaired)
    view.action("action.forget").onClick()
    await vi.waitFor(() => expect(view.last()?.kind).toBe("landing"))
    expect(await loadHost()).toEqual(repaired)
    expect(view.last()).toMatchObject({ storedHostName: "Studio 2" })
    expect(swMocks.unsubscribePush).not.toHaveBeenCalled()
  })

  it("forgets the pairing its screen showed, not one a retry read since", async () => {
    const { view } = await failed()
    const forget = view.action("action.forget")
    const repaired = { ...RECORD, tag: "tag-2", hostName: "Studio 2" }
    await saveHost(repaired)
    // A retry picks up the new pairing and is still connecting.
    tunnelMocks.resume.mockReturnValueOnce(new Promise(() => {}))
    view.action("action.retry").onClick()
    await vi.waitFor(() => expect(tunnelMocks.resume).toHaveBeenCalledTimes(2))
    forget.onClick()
    await vi.waitFor(() => expect(view.last()?.kind).toBe("landing"))
    expect(await loadHost()).toEqual(repaired)
  })
})

describe("Shell update requested by the Host", () => {
  function askForUpdate(tunnel: FakeTunnel): void {
    tunnel.oncontrol?.({ t: "bye", reason: "update_shell" } as Ctrl)
    tunnel.onclose?.({ code: 1000, reason: "" })
  }

  it("updates and reloads once, then shows an error instead", async () => {
    const first = await running()
    askForUpdate(first.tunnel)
    await vi.waitFor(() => expect(first.reload).toHaveBeenCalledTimes(1))
    expect(swMocks.update).toHaveBeenCalledTimes(1)

    // The reloaded Shell resumes and is asked again.
    const second = await running()
    askForUpdate(second.tunnel)
    await vi.waitFor(() =>
      expect(second.view.last()).toMatchObject({
        kind: "error",
        error: "protocol",
      })
    )
    expect(second.reload).not.toHaveBeenCalled()
    expect(swMocks.update).toHaveBeenCalledTimes(1)
  })
})

describe("pairing link opened in a running Shell", () => {
  it("starts again for a pairing fragment only", async () => {
    const { reload } = await running()
    history.replaceState(null, "", "/#section")
    window.dispatchEvent(new HashChangeEvent("hashchange"))
    expect(reload).not.toHaveBeenCalled()
    history.replaceState(null, "", "/#pair=eyJ2IjoxfQ")
    window.dispatchEvent(new HashChangeEvent("hashchange"))
    expect(reload).toHaveBeenCalledTimes(1)
    // Left for the next start to consume.
    expect(location.hash).toBe("#pair=eyJ2IjoxfQ")
  })
})

describe("pairing another computer at this address", () => {
  it("asks first and keeps the stored computer on cancel", async () => {
    history.replaceState(null, "", `/${pairingFragment(OTHER_HOST)}`)
    const { view, started } = startController()
    await started
    const screen = view.current("replace")
    expect(screen.storedHostName).toBe("Studio")
    screen.onCancel()
    expect(view.last()?.kind).toBe("landing")
    expect(await loadHost()).toEqual(RECORD)
    expect(tunnelMocks.pair).not.toHaveBeenCalled()
    expect(tunnelMocks.resume).not.toHaveBeenCalled()
  })

  it("replaces it on continue and ends the old push subscription", async () => {
    history.replaceState(null, "", `/${pairingFragment(OTHER_HOST)}`)
    const replaced = { ...RECORD, hostId: OTHER_HOST, hostName: "Laptop" }
    tunnelMocks.pair.mockImplementationOnce(
      async (_link: unknown, opts: PairOptions) => {
        expect(opts.replaces).toEqual({ hostId: RECORD.hostId, tag: "tag-1" })
        await saveHost(replaced)
        opts.onReplaced?.(RECORD)
        return {
          record: replaced,
          tunnel: { ...fakeTunnel(), hostName: "Laptop" },
        }
      }
    )
    const { view, started } = startController()
    await started
    view.current("replace").onContinue()
    await vi.waitFor(() => expect(view.last()?.kind).toBe("pair-form"))
    view.current("pair-form").onSubmit("Phone")
    await vi.waitFor(() => expect(view.frames).toHaveLength(1))
    expect(swMocks.unsubscribePush).toHaveBeenCalledTimes(1)
    expect(await loadHost()).toEqual(replaced)
  })

  it("ends the old push subscription once stored, even if pairing fails then", async () => {
    history.replaceState(null, "", `/${pairingFragment(OTHER_HOST)}`)
    tunnelMocks.pair.mockImplementationOnce(
      async (_link: unknown, opts: PairOptions) => {
        opts.onReplaced?.(RECORD)
        throw Object.assign(new Error("lost"), { code: "unreachable" })
      }
    )
    const { view, started } = startController()
    await started
    view.current("replace").onContinue()
    await vi.waitFor(() => expect(view.last()?.kind).toBe("pair-form"))
    view.current("pair-form").onSubmit("Phone")
    await vi.waitFor(() => expect(view.last()?.kind).toBe("error"))
    expect(swMocks.unsubscribePush).toHaveBeenCalledTimes(1)
  })

  it("asks about a computer another tab paired since this one started", async () => {
    setKvBackend(createMemoryBackend())
    const { view, started } = startController()
    await started
    view.current("landing")
    await saveHost(RECORD)
    const link = `${location.origin}/${pairingFragment(OTHER_HOST)}`
    expect(view.current("landing").onPaste(link)).toBeNull()
    await vi.waitFor(() => expect(view.last()?.kind).toBe("replace"))
    expect(view.current("replace").storedHostName).toBe("Studio")
  })

  it("asks again when another tab paired during the approval", async () => {
    setKvBackend(createMemoryBackend())
    history.replaceState(null, "", `/${pairingFragment(OTHER_HOST)}`)
    const answer = vi.fn()
    tunnelMocks.pair.mockImplementationOnce(
      async (_link: unknown, opts: PairOptions) => {
        expect(opts.replaces).toBeNull()
        const yes = await opts.confirmReplace!(RECORD)
        answer(yes)
        if (!yes) throw opts.signal?.reason
        throw new Error("unexpected")
      }
    )
    const { view, started } = startController()
    await started
    view.current("pair-form").onSubmit("Phone")
    await vi.waitFor(() => expect(view.last()?.kind).toBe("replace"))
    expect(view.current("replace").storedHostName).toBe("Studio")
    view.current("replace").onCancel()
    await vi.waitFor(() => expect(view.last()?.kind).toBe("landing"))
    expect(answer).toHaveBeenCalledWith(false)
    expect(view.current("landing").storedHostName).toBe("Studio")
  })

  it("resumes when the paired tunnel closed while the user decided", async () => {
    history.replaceState(null, "", `/${pairingFragment(RECORD.hostId)}`)
    tunnelMocks.pair.mockResolvedValueOnce({
      record: RECORD,
      tunnel: { ...fakeTunnel(), isClosed: true },
    })
    tunnelMocks.resume.mockResolvedValueOnce(fakeTunnel())
    const { view, started } = startController()
    await started
    view.current("pair-form").onSubmit("Phone")
    await vi.waitFor(() => expect(tunnelMocks.resume).toHaveBeenCalledTimes(1))
    await vi.waitFor(() => expect(view.frames).toHaveLength(1))
  })

  it("pairs the same computer again without asking", async () => {
    history.replaceState(null, "", `/${pairingFragment(RECORD.hostId)}`)
    tunnelMocks.pair.mockResolvedValueOnce({
      record: RECORD,
      tunnel: fakeTunnel(),
    })
    const { view, started } = startController()
    await started
    view.current("pair-form").onSubmit("Phone")
    await vi.waitFor(() => expect(view.frames).toHaveLength(1))
    expect(swMocks.unsubscribePush).not.toHaveBeenCalled()
  })
})

describe("page address bound to its computer", () => {
  const page = `${RECORD.hostId}.cn.relay.example`

  it("refuses another computer's link before connecting", async () => {
    history.replaceState(null, "", `/${pairingFragment(OTHER_HOST)}`)
    const { view, started } = startController({ hostname: () => page })
    await started
    expect(view.last()).toMatchObject({ kind: "error", error: "wrong_host" })
    expect(tunnelMocks.pair).not.toHaveBeenCalled()
    expect(tunnelMocks.resume).not.toHaveBeenCalled()
  })

  it("takes its own computer's link", async () => {
    history.replaceState(null, "", `/${pairingFragment(RECORD.hostId)}`)
    const { view, started } = startController({ hostname: () => page })
    await started
    expect(view.last()?.kind).toBe("pair-form")
  })

  it("names a failed identity check", async () => {
    history.replaceState(null, "", `/${pairingFragment(RECORD.hostId)}`)
    tunnelMocks.pair.mockRejectedValueOnce({ code: "host_identity" })
    const { view, started } = startController({ hostname: () => page })
    await started
    view.current("pair-form").onSubmit("Phone")
    await vi.waitFor(() =>
      expect(view.last()).toMatchObject({
        kind: "error",
        error: "host_identity",
      })
    )
  })
})

describe("pasted pairing link", () => {
  async function landing() {
    setKvBackend(createMemoryBackend())
    const shell = startController()
    await shell.started
    shell.view.current("landing")
    return shell
  }

  it("takes a link of this page's origin", async () => {
    const { view } = await landing()
    const link = `${location.origin}/${pairingFragment(OTHER_HOST)}`
    expect(view.current("landing").onPaste(link)).toBeNull()
    await vi.waitFor(() => expect(view.last()?.kind).toBe("pair-form"))
    expect(view.current("pair-form").hostName).toBe("Laptop")
  })

  it("refuses another origin's link", async () => {
    const { view } = await landing()
    const link = `https://elsewhere.example/${pairingFragment(OTHER_HOST)}`
    expect(view.current("landing").onPaste(link)).toBe("paste.wrongOrigin")
    expect(view.current("landing").onPaste("hello")).toBe("paste.badLink")
    expect(view.last()?.kind).toBe("landing")
  })
})

describe("add to Home Screen offer", () => {
  it("is offered where asked for, with the link to copy", async () => {
    const fragment = pairingFragment(RECORD.hostId)
    history.replaceState(null, "", `/${fragment}`)
    const shell = startController({ offersInstall: () => true })
    await shell.started
    const install = shell.view.current("pair-form").install
    expect(install).not.toBeNull()
    expect(await install?.onCopy()).toBe(true)
    const link = `${location.origin}/?hl=en${fragment}`
    expect(shell.copyText).toHaveBeenCalledWith(link)
  })

  it("is not offered elsewhere", async () => {
    history.replaceState(null, "", `/${pairingFragment(RECORD.hostId)}`)
    const { view, started } = startController({ offersInstall: () => false })
    await started
    expect(view.current("pair-form").install).toBeNull()
  })
})

describe("open in the app offer", () => {
  it("hands the app this very link, and only on a phone", async () => {
    const fragment = pairingFragment(RECORD.hostId)
    history.replaceState(null, "", `/${fragment}`)
    const phone = startController({ offersApp: () => true })
    await phone.started
    expect(phone.view.current("pair-form").appLink).toBe(
      codegAppLink(`${location.origin}/?hl=en${fragment}`)
    )

    history.replaceState(null, "", `/${fragment}`)
    const computer = startController({ offersApp: () => false })
    await computer.started
    expect(computer.view.current("pair-form").appLink).toBeNull()
  })
})

describe("computer offline for a long time", () => {
  async function offline(hostname: string) {
    let now = 1_000_000
    tunnelMocks.resume.mockRejectedValue({ code: "host_offline" })
    const shell = startController({ now: () => now, hostname: () => hostname })
    await shell.started
    await vi.waitFor(() =>
      expect(shell.view.last()).toMatchObject({
        kind: "error",
        error: "host_offline",
        retrying: true,
      })
    )
    const { view } = shell
    /** Moves the clock and lets one more resume fail. */
    const failAgainAfter = async (ms: number) => {
      now += ms
      const shown = view.screens.length
      view.action("action.retry").onClick()
      await vi.waitFor(() => expect(view.screens.length).toBeGreaterThan(shown))
      return view.current("error")
    }
    return { view, failAgainAfter }
  }

  function labels(screen: Extract<Screen, { kind: "error" }>): string[] {
    return screen.actions.map((a) => a.label)
  }

  it("hints after ten minutes, with paste on a self-hosted page", async () => {
    const { view, failAgainAfter } = await offline("relay-a.example")
    expect(view.current("error").note).toBeNull()
    expect((await failAgainAfter(HOST_OFFLINE_HINT_MS - 1)).note).toBeNull()
    const hinted = await failAgainAfter(1)
    expect(hinted.note).toBe("hint.hostLongOffline")
    expect(labels(hinted)).toContain("action.pasteLink")
    // The entry leads to the landing screen and its paste field.
    view.action("action.pasteLink").onClick()
    expect(view.last()?.kind).toBe("landing")
  })

  it("has no paste entry on a computer's own page", async () => {
    const page = `${RECORD.hostId}.cn.relay.example`
    const { view, failAgainAfter } = await offline(page)
    const hinted = await failAgainAfter(HOST_OFFLINE_HINT_MS)
    expect(hinted.note).toBe("hint.hostLongOffline")
    expect(labels(hinted)).not.toContain("action.pasteLink")
    view.action("action.forget").onClick()
    await vi.waitFor(() => expect(view.last()?.kind).toBe("landing"))
  })
})

describe("browser support", () => {
  it("says the browser is too old without X25519 or Ed25519", async () => {
    const { view, started } = startController({
      cryptoSupported: async () => false,
    })
    await started
    expect(view.last()).toMatchObject({
      kind: "error",
      error: "outdated",
      actions: [],
    })
    expect(tunnelMocks.resume).not.toHaveBeenCalled()
  })
})

describe("a phone browser that cannot pair", () => {
  it("still hands a scanned link to the app", async () => {
    const fragment = pairingFragment(RECORD.hostId)
    history.replaceState(null, "", `/${fragment}`)
    const env = { cryptoSupported: async () => false, offersApp: () => true }
    const scanned = startController(env)
    await scanned.started
    expect(scanned.view.last()).toMatchObject({
      kind: "error",
      error: "outdated",
      appLink: codegAppLink(`${location.origin}/?hl=en${fragment}`),
    })

    // Opened without a link: nothing to hand over.
    const plain = startController(env)
    await plain.started
    expect(plain.view.last()).toMatchObject({ appLink: null })
  })
})

describe("persistent storage", () => {
  function fakeStorage(persisted: boolean) {
    const storage = {
      persisted: vi.fn(async () => persisted),
      persist: vi.fn(async () => true),
    }
    Object.defineProperty(navigator, "storage", {
      configurable: true,
      value: storage,
    })
    return storage
  }

  it("asks after connecting while storage is not persistent", async () => {
    const storage = fakeStorage(false)
    await running()
    await vi.waitFor(() => expect(storage.persist).toHaveBeenCalledTimes(1))
  })

  it("asks after pairing too", async () => {
    const storage = fakeStorage(false)
    history.replaceState(null, "", `/${pairingFragment(RECORD.hostId)}`)
    tunnelMocks.pair.mockResolvedValueOnce({
      record: RECORD,
      tunnel: fakeTunnel(),
    })
    const { view, started } = startController()
    await started
    view.current("pair-form").onSubmit("Phone")
    await vi.waitFor(() => expect(storage.persist).toHaveBeenCalledTimes(1))
  })

  it("does not ask once it is", async () => {
    const storage = fakeStorage(true)
    await running()
    await vi.waitFor(() => expect(storage.persisted).toHaveBeenCalled())
    expect(storage.persist).not.toHaveBeenCalled()
  })
})

describe("computer name on the page", () => {
  it("names the manifest, the iOS title and the tab", async () => {
    await running()
    const manifest = document.querySelector('link[rel="manifest"]')
    const titleSelector = 'meta[name="apple-mobile-web-app-title"]'
    const title = document.querySelector(titleSelector)
    expect(manifest?.getAttribute("href")).toBe(`${MANIFEST_URL}?name=Studio`)
    expect(title?.getAttribute("content")).toBe("Studio")
    expect(document.title).toBe("Studio")
  })
})

describe("page visibility", () => {
  it("tells the tunnel and probes when the network is back", async () => {
    await running()
    expect(tunnelMocks.setPageVisible).toHaveBeenCalledWith(true)
    tunnelMocks.setPageVisible.mockClear()
    document.dispatchEvent(new Event("visibilitychange"))
    expect(tunnelMocks.setPageVisible).toHaveBeenCalledWith(true)
    window.dispatchEvent(new Event("online"))
    expect(tunnelMocks.probe).toHaveBeenCalled()
  })
})

describe("opening a conversation from a notification", () => {
  function spyOpen() {
    const spy = vi.spyOn(AppBridge.prototype, "requestOpenConversation")
    spy.mockImplementation(() => {})
    return spy
  }

  it("forwards #open= after connecting and clears it", async () => {
    const open = spyOpen()
    history.replaceState(null, "", `/#open=${RECORD.hostId}:42`)
    await running()
    expect(open).toHaveBeenCalledWith(RECORD.hostId, 42)
    expect(location.hash).toBe("")
  })

  it("passes the worker's request to the bridge", async () => {
    const open = spyOpen()
    await running()
    swMocks.handlers?.onOpenConversation(RECORD.hostId, 7)
    expect(open).toHaveBeenCalledWith(RECORD.hostId, 7)
  })
})
