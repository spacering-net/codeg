// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { Translate } from "../i18n/index.ts"
import { createMemoryBackend, setKvBackend } from "../store/db.ts"
import { loadHost, saveHost, type HostRecord } from "../store/devices.ts"
import { fakeChannel } from "../testing/fake-port.ts"
import type { Ctrl, Tunnel } from "../tunnel/client.ts"
import type { Action, Banner, Screen, ShellView } from "../ui/view.ts"

const tunnelMocks = vi.hoisted(() => ({ pair: vi.fn(), resume: vi.fn() }))
vi.mock("../tunnel/client.ts", () => tunnelMocks)

const swMocks = vi.hoisted(() => ({ update: vi.fn() }))
vi.mock("./sw-link.ts", async (importActual) => {
  const actual = await importActual<typeof import("./sw-link.ts")>()
  class FakeSwLink {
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
  }
  return { ...actual, SwLink: FakeSwLink }
})

const { ShellController } = await import("./controller.ts")

const RECORD: HostRecord = {
  hostId: "fvyrmqvxe2yeialcpsu7xlbs6u",
  hostNoisePk: "pk",
  hostName: "Studio",
  tag: "tag-1",
  token: "token",
  relays: [{ id: "srn", url: "https://relay-a.example" }],
  pairedAt: 1_700_000_000_000,
}

interface FakeTunnel {
  hostVersion: string
  hostName: string
  buildId: string
  onclose: ((info: { code: number; reason: string }) => void) | null
  oncontrol: ((msg: Ctrl) => void) | null
  close(): void
}

function fakeTunnel(buildId = "build-1"): FakeTunnel {
  return {
    hostVersion: "1.0.0",
    hostName: RECORD.hostName,
    buildId,
    onclose: null,
    oncontrol: null,
    close: vi.fn(),
  }
}

class FakeView {
  screens: Screen[] = []
  frames: HTMLIFrameElement[] = []
  banner: Banner | null = null

  show(screen: Screen): void {
    this.screens.push(screen)
  }
  showApp(frame: HTMLIFrameElement): void {
    if (!frame.isConnected) document.body.append(frame)
    if (!this.frames.includes(frame)) this.frames.push(frame)
  }
  clearApp(): void {}
  setBanner(banner: Banner | null): void {
    this.banner = banner
  }

  last(): Screen | undefined {
    return this.screens.at(-1)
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

function startController() {
  const view = new FakeView()
  const reload = vi.fn()
  const controller = new ShellController(view as unknown as ShellView, t, {
    reload,
  })
  return { view, reload, started: controller.start() }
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
  swMocks.update.mockReset()
  swMocks.update.mockResolvedValue(undefined)
})

afterEach(() => {
  setKvBackend(null)
  document.body.replaceChildren()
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
  })

  it("leaves a pairing another tab made since", async () => {
    const { view } = await failed()
    const repaired = { ...RECORD, tag: "tag-2", hostName: "Studio 2" }
    await saveHost(repaired)
    view.action("action.forget").onClick()
    await vi.waitFor(() => expect(view.last()?.kind).toBe("landing"))
    expect(await loadHost()).toEqual(repaired)
    expect(view.last()).toMatchObject({ storedHostName: "Studio 2" })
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
