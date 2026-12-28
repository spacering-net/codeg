import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import type { WebServerInfo, WebServiceConfig } from "@/lib/api"
import type {
  DirectDevice,
  RelayDevice,
  RelayLinkStatus,
  RelayStatus,
} from "@/lib/remote-access/types"

const api = vi.hoisted(() => ({
  getWebServerStatus: vi.fn<() => Promise<WebServerInfo | null>>(),
  getWebServiceConfig: vi.fn<() => Promise<WebServiceConfig>>(),
  startWebServer: vi.fn<() => Promise<WebServerInfo>>(),
  stopWebServer: vi.fn<() => Promise<void>>(),
  openSettingsWindow: vi.fn(async () => {}),
}))
vi.mock("@/lib/api", () => ({
  ...api,
  DEFAULT_WEB_SERVICE_HOST: "0.0.0.0",
  WEB_SERVICE_HOSTS: ["0.0.0.0", "127.0.0.1"],
  WEB_SERVICE_STATUS_CHANGED_EVENT: "web-service://status-changed",
}))
const relayApi = vi.hoisted(() => ({
  getRelayStatus: vi.fn<() => Promise<RelayStatus>>(),
  setRelaySrnEnabled: vi.fn<(enabled: boolean) => Promise<RelayStatus>>(),
  updateOwnRelay:
    vi.fn<
      (params: { id: string; enabled?: boolean | null }) => Promise<unknown>
    >(),
  listRelayDevices: vi.fn<() => Promise<RelayDevice[]>>(),
  listDirectDevices: vi.fn<() => Promise<DirectDevice[]>>(),
  listRelayApprovals: vi.fn(async () => []),
  getDirectAccessClients: vi.fn<() => Promise<{ online: number }>>(),
}))
vi.mock("@/lib/remote-access/api", () => relayApi)
const instance = vi.hoisted(() => ({
  startInstanceSignIn: vi.fn<() => Promise<null>>(),
}))
vi.mock("@/lib/srn-account/instance", () => instance)
const toast = vi.hoisted(() => ({ error: vi.fn(), success: vi.fn() }))
vi.mock("sonner", () => ({ toast }))
// The dialog has its own tests; here only whether it is asked to open.
vi.mock("@/components/remote-access/connect-device-dialog", () => ({
  ConnectDeviceDialog: ({ open }: { open: boolean }) =>
    open ? <div data-testid="connect-device-dialog" /> : null,
}))

// Several hooks follow the same event (the client count and, while the
// popover is open, the direct-access device list).
const handlers = new Map<string, Set<(payload: unknown) => void>>()
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn((event: string, handler: (payload: unknown) => void) => {
    const set = handlers.get(event) ?? new Set()
    set.add(handler)
    handlers.set(event, set)
    return Promise.resolve(() => set.delete(handler))
  }),
  onTransportReconnect: () => null,
}))
const runtime = vi.hoisted(() => ({
  desktop: true,
  remote: false,
  embedded: false,
}))
vi.mock("@/lib/transport", () => ({
  isDesktop: () => runtime.desktop,
  isRemoteDesktopMode: () => runtime.remote,
}))
vi.mock("@/lib/relay/embedded", () => ({
  isRelayEmbedded: () => runtime.embedded,
  isReachedThroughRelay: () => runtime.embedded,
}))

import { StatusBarRemoteAccess } from "./status-bar-remote-access"
import { srnRegion, srnRegionStatus } from "@/lib/remote-access/testing"
import enMessages from "@/i18n/messages/en.json"

function info(overrides: Partial<WebServerInfo> = {}): WebServerInfo {
  return {
    port: 3080,
    token: "secret",
    addresses: ["http://127.0.0.1:3080", "http://192.168.1.5:3080"],
    bindHost: "0.0.0.0",
    ...overrides,
  }
}

function config(overrides: Partial<WebServiceConfig> = {}): WebServiceConfig {
  return {
    token: "secret",
    port: 3080,
    autoStart: false,
    host: null,
    ...overrides,
  }
}

function link(overrides: Partial<RelayLinkStatus> = {}): RelayLinkStatus {
  return {
    id: "srn",
    kind: "srn",
    name: "SpaceRing",
    url: "https://relay.codeg.app",
    enabled: true,
    state: "online",
    error: null,
    limits: null,
    tier: "free",
    region: null,
    shell: true,
    ...overrides,
  }
}

function ownLink(overrides: Partial<RelayLinkStatus> = {}): RelayLinkStatus {
  return link({
    id: "own-1",
    kind: "own",
    name: "home-relay",
    url: "https://relay.example.org",
    tier: null,
    ...overrides,
  })
}

/** A region chosen and SpaceRing switched off, signed in. */
function relayStatus(overrides: Partial<RelayStatus> = {}): RelayStatus {
  return {
    enabled: false,
    hostId: null,
    srn: { signedIn: true, needsScope: false, displayName: "me" },
    links: [link({ enabled: false, state: "off" })],
    maxOwnRelays: 5,
    useProxy: true,
    clockSkewSecs: null,
    onlineDevices: 0,
    pairing: null,
    srnRegion: srnRegionStatus({
      selected: "kr",
      selectedState: "ok",
      regions: [srnRegion({ id: "kr", name: "Korea", names: {} })],
    }),
    ...overrides,
  }
}

function device(overrides: Partial<RelayDevice> = {}): RelayDevice {
  return {
    id: 1,
    name: "iPhone · Safari",
    userAgent: "Mozilla/5.0 (iPhone)",
    pairedAt: 0,
    lastSeenAt: Date.now(),
    online: true,
    viaRelayId: "srn",
    lastRelayId: null,
    excludedFrom: [],
    push: false,
    ...overrides,
  }
}

function directDevice(overrides: Partial<DirectDevice> = {}): DirectDevice {
  return {
    id: 7,
    name: "MacBook Air · Safari",
    userAgent: "Mozilla/5.0 (Macintosh)",
    createdAt: 0,
    lastSeenAt: Date.now() - 5 * 60_000,
    online: true,
    current: false,
    ...overrides,
  }
}

function mount() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <StatusBarRemoteAccess />
    </NextIntlClientProvider>
  )
}

function trigger() {
  return screen.getByRole("button", { name: "Remote access" })
}

function deviceCount() {
  return screen.getByTestId("remote-access-device-count")
}

async function openPopover() {
  fireEvent.click(trigger())
  await screen.findByText("Connection methods")
}

function emit(event: string, payload: unknown = null) {
  return act(async () => {
    for (const handler of handlers.get(event) ?? []) handler(payload)
  })
}

beforeEach(() => {
  vi.clearAllMocks()
  handlers.clear()
  localStorage.clear()
  runtime.desktop = true
  runtime.remote = false
  runtime.embedded = false
  api.getWebServerStatus.mockResolvedValue(null)
  api.getWebServiceConfig.mockResolvedValue(config())
  api.startWebServer.mockResolvedValue(info())
  api.stopWebServer.mockResolvedValue(undefined)
  relayApi.getRelayStatus.mockResolvedValue(relayStatus())
  relayApi.setRelaySrnEnabled.mockResolvedValue(relayStatus())
  relayApi.updateOwnRelay.mockResolvedValue(ownLink())
  relayApi.listRelayDevices.mockResolvedValue([])
  relayApi.listDirectDevices.mockResolvedValue([])
  relayApi.getDirectAccessClients.mockResolvedValue({ online: 0 })
  instance.startInstanceSignIn.mockResolvedValue(null)
})

describe("StatusBarRemoteAccess", () => {
  /** A remote-desktop window's calls go to the remote server, whose remote
   *  access is not this computer's. */
  it("is not there in a remote-desktop window, and asks nothing", async () => {
    runtime.remote = true
    const { container } = mount()
    await act(async () => {})
    expect(container).toBeEmptyDOMElement()
    expect(api.getWebServerStatus).not.toHaveBeenCalled()
    expect(relayApi.getRelayStatus).not.toHaveBeenCalled()
  })

  /** A remote-desktop window mounts this before its remote transport is
   *  set up; its URL already says it is remote. */
  it("is not there in a remote-desktop window mounted before its transport", async () => {
    window.history.replaceState(null, "", "/workspace?remoteConnectionId=4")
    try {
      const { container } = mount()
      runtime.remote = true
      await act(async () => {})
      expect(container).toBeEmptyDOMElement()
      expect(api.getWebServerStatus).not.toHaveBeenCalled()
      expect(relayApi.getRelayStatus).not.toHaveBeenCalled()
    } finally {
      window.history.replaceState(null, "", "/")
    }
  })

  it("is not there inside the relay Shell, and asks nothing", async () => {
    runtime.desktop = false
    runtime.embedded = true
    const { container } = mount()
    await act(async () => {})
    expect(container).toBeEmptyDOMElement()
    expect(relayApi.getRelayStatus).not.toHaveBeenCalled()
  })

  /** codeg-server's own browsers see it too: direct access is how they got
   *  here, always on and not theirs to switch off. */
  it("shows a codeg-server browser its own direct access", async () => {
    runtime.desktop = false
    relayApi.getDirectAccessClients.mockResolvedValue({ online: 1 })
    mount()
    await waitFor(() =>
      expect(trigger()).toHaveAttribute("data-tone", "online")
    )
    await openPopover()
    expect(
      screen.getByText("Reachable only through direct access")
    ).toBeInTheDocument()
    expect(screen.getByText("You're using it right now")).toBeInTheDocument()
    expect(screen.queryByRole("switch", { name: "Direct access" })).toBeNull()
    expect(
      screen.getByRole("switch", { name: "SpaceRing relay" })
    ).toBeInTheDocument()
    expect(api.getWebServerStatus).not.toHaveBeenCalled()
  })

  it("says it is off, then turns green while listening", async () => {
    mount()
    await waitFor(() =>
      expect(trigger()).toHaveAttribute(
        "title",
        "Remote access · Remote access is off"
      )
    )
    expect(trigger()).toHaveAttribute("data-tone", "idle")
    await openPopover()
    expect(
      screen.getByRole("button", { name: /Turn on with SpaceRing relay/ })
    ).toBeInTheDocument()
    expect(screen.queryByText("In use")).toBeNull()

    api.getWebServerStatus.mockResolvedValue(info())
    await emit("web-service://status-changed", { running: true })
    await waitFor(() =>
      expect(trigger()).toHaveAttribute(
        "title",
        "Remote access · Reachable only through direct access"
      )
    )
    expect(trigger()).toHaveAttribute("data-tone", "online")
    expect(screen.getByText("192.168.1.5:3080")).toBeInTheDocument()
  })

  it("turns SpaceRing on from the off state", async () => {
    mount()
    await waitFor(() => expect(relayApi.getRelayStatus).toHaveBeenCalled())
    await openPopover()
    fireEvent.click(
      screen.getByRole("button", { name: /Turn on with SpaceRing relay/ })
    )
    await waitFor(() =>
      expect(relayApi.setRelaySrnEnabled).toHaveBeenCalledWith(true)
    )
  })

  /** The region is asked for by Settings the first time. */
  it("leaves the first region to Settings", async () => {
    relayApi.getRelayStatus.mockResolvedValue(
      relayStatus({ srnRegion: srnRegionStatus() })
    )
    mount()
    await waitFor(() => expect(relayApi.getRelayStatus).toHaveBeenCalled())
    await openPopover()
    fireEvent.click(
      screen.getByRole("button", { name: /Turn on with SpaceRing relay/ })
    )
    expect(api.openSettingsWindow).toHaveBeenCalledWith("remote-access")
    // Settings opens with the region dialog up.
    expect(localStorage.getItem("codeg:relay-choose-srn-region")).not.toBeNull()
    expect(relayApi.setRelaySrnEnabled).not.toHaveBeenCalled()
  })

  /** A failed turn-on is said as one: not the link's "retrying". */
  it("says a failed turn-on of SpaceRing as a failure", async () => {
    relayApi.setRelaySrnEnabled.mockRejectedValue({
      code: "network_error",
      message: "unreachable",
      detail: "unreachable",
    })
    mount()
    await waitFor(() => expect(relayApi.getRelayStatus).toHaveBeenCalled())
    await openPopover()
    fireEvent.click(
      screen.getByRole("button", { name: /Turn on with SpaceRing relay/ })
    )
    await waitFor(() =>
      expect(toast.error).toHaveBeenCalledWith(
        enMessages.RemoteAccessSettings.relay.enableError.unreachable
      )
    )
    expect(toast.error).not.toHaveBeenCalledWith(
      expect.stringContaining("retrying")
    )
  })

  it("signs in to SpaceRing in place when signed out", async () => {
    relayApi.getRelayStatus.mockResolvedValue(
      relayStatus({
        srn: { signedIn: false, needsScope: false, displayName: null },
      })
    )
    mount()
    await waitFor(() => expect(relayApi.getRelayStatus).toHaveBeenCalled())
    await openPopover()
    // Signed out and off: the row offers a sign-in instead of its switch.
    expect(screen.queryByRole("switch", { name: "SpaceRing relay" })).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }))
    expect(instance.startInstanceSignIn).toHaveBeenCalledTimes(1)
    expect(api.openSettingsWindow).not.toHaveBeenCalled()
  })

  it("turns amber and offers a sign-in when SpaceRing is signed out", async () => {
    api.getWebServerStatus.mockResolvedValue(info())
    relayApi.getRelayStatus.mockResolvedValue(
      relayStatus({
        enabled: true,
        srn: { signedIn: false, needsScope: false, displayName: null },
        links: [
          link({
            state: "error",
            error: { code: "srn_signed_out", message: "" },
          }),
        ],
      })
    )
    instance.startInstanceSignIn.mockRejectedValue({
      code: "network",
      message: "offline",
    })
    mount()
    await waitFor(() =>
      expect(trigger()).toHaveAttribute("data-tone", "warning")
    )
    expect(screen.getByTestId("remote-access-problem-dot")).toBeInTheDocument()
    expect(trigger().getAttribute("title")).toContain("needs attention")
    await openPopover()
    expect(
      screen.getByText("Reachable only through direct access")
    ).toBeInTheDocument()
    expect(
      screen.getByText("SpaceRing relay needs attention")
    ).toBeInTheDocument()
    expect(screen.getByRole("alert")).toHaveTextContent(
      "You're signed out of SpaceRing"
    )
    // Switched on, it can still be switched off from here.
    expect(
      screen.getByRole("switch", { name: "SpaceRing relay" })
    ).toBeChecked()

    fireEvent.click(screen.getByRole("button", { name: "Sign in again" }))
    expect(instance.startInstanceSignIn).toHaveBeenCalledTimes(1)
    await waitFor(() => expect(toast.error).toHaveBeenCalled())
  })

  it("says what is in use and lists the devices", async () => {
    api.getWebServerStatus.mockResolvedValue(info())
    relayApi.getRelayStatus.mockResolvedValue(
      relayStatus({
        enabled: true,
        links: [link(), ownLink()],
        onlineDevices: 1,
      })
    )
    relayApi.getDirectAccessClients.mockResolvedValue({ online: 1 })
    relayApi.listRelayDevices.mockResolvedValue([
      device(),
      device({ id: 2, name: "Old laptop", online: false }),
    ])
    relayApi.listDirectDevices.mockResolvedValue([
      directDevice(),
      directDevice({ id: 8, name: "Gone", online: false }),
    ])
    mount()
    await waitFor(() => expect(deviceCount()).toHaveTextContent("2"))
    await openPopover()
    expect(screen.getByText("Reachable from any network")).toBeInTheDocument()
    expect(
      screen.getByText("SpaceRing (Korea) · home-relay · Direct access")
    ).toBeInTheDocument()
    expect(await screen.findByText("iPhone · Safari")).toBeInTheDocument()
    expect(screen.getByText("via SpaceRing · now")).toBeInTheDocument()
    expect(await screen.findByText("MacBook Air · Safari")).toBeInTheDocument()
    expect(
      screen.getByText("Direct access · 5 minutes ago")
    ).toBeInTheDocument()
    expect(screen.queryByText("Old laptop")).toBeNull()
    expect(screen.queryByText("Gone")).toBeNull()
    expect(screen.getByText("Online · Korea")).toBeInTheDocument()

    await emit("web-service://clients-changed", { online: 0 })
    await waitFor(() => expect(deviceCount()).toHaveTextContent("1"))
  })

  /** Browsers not listed one by one are still counted, in one row. */
  it("shows unlisted direct-access browsers as one row", async () => {
    api.getWebServerStatus.mockResolvedValue(info())
    relayApi.getDirectAccessClients.mockResolvedValue({ online: 2 })
    mount()
    await waitFor(() => expect(deviceCount()).toHaveTextContent("2"))
    await openPopover()
    expect(await screen.findByText("2 browsers")).toBeInTheDocument()
    expect(screen.getByText("In use")).toBeInTheDocument()
  })

  it("switches SpaceRing and each self-hosted relay on its own", async () => {
    relayApi.getRelayStatus.mockResolvedValue(
      relayStatus({ enabled: true, links: [link(), ownLink()] })
    )
    relayApi.updateOwnRelay.mockRejectedValue({ message: "boom" })
    mount()
    await waitFor(() => expect(relayApi.getRelayStatus).toHaveBeenCalled())
    await openPopover()

    fireEvent.click(screen.getByRole("switch", { name: "SpaceRing relay" }))
    await waitFor(() =>
      expect(relayApi.setRelaySrnEnabled).toHaveBeenCalledWith(false)
    )

    fireEvent.click(screen.getByRole("switch", { name: "home-relay" }))
    await waitFor(() =>
      expect(relayApi.updateOwnRelay).toHaveBeenCalledWith({
        id: "own-1",
        enabled: false,
      })
    )
    await waitFor(() => expect(toast.error).toHaveBeenCalled())
  })

  /** Every interface means the local network: that start asks first, and
   *  nothing starts until the person confirms. */
  it("asks before a start that opens direct access to the network", async () => {
    mount()
    await waitFor(() => expect(api.getWebServerStatus).toHaveBeenCalled())
    await openPopover()
    fireEvent.click(screen.getByRole("switch", { name: "Direct access" }))

    expect(
      await screen.findByText("Open Codeg to your network?")
    ).toBeInTheDocument()
    expect(api.startWebServer).not.toHaveBeenCalled()

    fireEvent.click(screen.getByRole("button", { name: "Start" }))
    await waitFor(() => expect(api.startWebServer).toHaveBeenCalledTimes(1))
    // What was confirmed is what gets bound; the token stays the saved one.
    expect(api.startWebServer).toHaveBeenCalledWith({
      host: "0.0.0.0",
      port: 3080,
    })
    await waitFor(() =>
      expect(trigger()).toHaveAttribute("data-tone", "online")
    )
  })

  /** Settings has switched to every interface since the popover last read
   *  the host: the start must re-read, ask, and bind what it asked about. */
  it("re-reads the saved host at the moment of starting", async () => {
    api.getWebServiceConfig.mockResolvedValue(config({ host: "127.0.0.1" }))
    mount()
    await waitFor(() => expect(api.getWebServerStatus).toHaveBeenCalled())
    await openPopover()

    api.getWebServiceConfig.mockResolvedValue(config({ host: "0.0.0.0" }))
    fireEvent.click(screen.getByRole("switch", { name: "Direct access" }))
    expect(
      await screen.findByText("Open Codeg to your network?")
    ).toBeInTheDocument()
    expect(screen.getByText(/listen on 0\.0\.0\.0:3080/)).toBeInTheDocument()
    expect(api.startWebServer).not.toHaveBeenCalled()

    fireEvent.click(screen.getByRole("button", { name: "Start" }))
    await waitFor(() =>
      expect(api.startWebServer).toHaveBeenCalledWith({
        host: "0.0.0.0",
        port: 3080,
      })
    )
  })

  it("starts nothing when the saved settings cannot be read", async () => {
    mount()
    await waitFor(() => expect(api.getWebServerStatus).toHaveBeenCalled())
    await openPopover()
    api.getWebServiceConfig.mockRejectedValue({ message: "db locked" })
    fireEvent.click(screen.getByRole("switch", { name: "Direct access" }))
    await waitFor(() => expect(toast.error).toHaveBeenCalledWith("db locked"))
    expect(api.startWebServer).not.toHaveBeenCalled()
    expect(screen.queryByText("Open Codeg to your network?")).toBeNull()
  })

  it("starts nothing when the confirmation is cancelled", async () => {
    mount()
    await waitFor(() => expect(api.getWebServerStatus).toHaveBeenCalled())
    await openPopover()
    fireEvent.click(screen.getByRole("switch", { name: "Direct access" }))
    fireEvent.click(await screen.findByRole("button", { name: "Cancel" }))
    await act(async () => {})
    expect(api.startWebServer).not.toHaveBeenCalled()
  })

  it("starts a loopback-only direct access without asking", async () => {
    api.getWebServiceConfig.mockResolvedValue(config({ host: "127.0.0.1" }))
    api.startWebServer.mockResolvedValue(
      info({ bindHost: "127.0.0.1", addresses: ["http://127.0.0.1:3080"] })
    )
    mount()
    await waitFor(() => expect(api.getWebServerStatus).toHaveBeenCalled())
    await openPopover()
    fireEvent.click(screen.getByRole("switch", { name: "Direct access" }))
    await waitFor(() =>
      expect(api.startWebServer).toHaveBeenCalledWith({
        host: "127.0.0.1",
        port: 3080,
      })
    )
    expect(screen.queryByText("Open Codeg to your network?")).toBeNull()
  })

  it("stops without asking", async () => {
    api.getWebServerStatus.mockResolvedValue(info())
    mount()
    await waitFor(() =>
      expect(trigger()).toHaveAttribute("data-tone", "online")
    )
    await openPopover()
    fireEvent.click(screen.getByRole("switch", { name: "Direct access" }))
    await waitFor(() => expect(api.stopWebServer).toHaveBeenCalledTimes(1))
    await waitFor(() => expect(trigger()).toHaveAttribute("data-tone", "idle"))
  })

  it("says the port is taken and offers to change it", async () => {
    api.getWebServiceConfig.mockResolvedValue(
      config({ host: "127.0.0.1", port: 4000 })
    )
    api.startWebServer.mockRejectedValue({ message: "web_server.port_in_use" })
    mount()
    await waitFor(() => expect(api.getWebServerStatus).toHaveBeenCalled())
    await openPopover()
    fireEvent.click(screen.getByRole("switch", { name: "Direct access" }))
    await waitFor(() =>
      expect(toast.error).toHaveBeenCalledWith(
        expect.stringContaining("Port 4000 is already in use")
      )
    )
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Port 4000 is in use, so direct access didn't start."
    )
    expect(screen.getByText("Port 4000 is in use")).toBeInTheDocument()
    expect(trigger()).toHaveAttribute("data-tone", "warning")

    fireEvent.click(screen.getByRole("button", { name: "Change port" }))
    expect(api.openSettingsWindow).toHaveBeenCalledWith("remote-access")
  })

  it("opens the Remote access settings page", async () => {
    api.getWebServerStatus.mockResolvedValue(info())
    mount()
    await waitFor(() =>
      expect(trigger()).toHaveAttribute("data-tone", "online")
    )
    await openPopover()
    fireEvent.click(
      screen.getByRole("button", { name: "Remote access settings" })
    )
    expect(api.openSettingsWindow).toHaveBeenCalledWith("remote-access")
  })

  it("adds a device once something is reachable", async () => {
    api.getWebServerStatus.mockResolvedValue(info())
    mount()
    await waitFor(() =>
      expect(trigger()).toHaveAttribute("data-tone", "online")
    )
    await openPopover()
    fireEvent.click(screen.getByRole("button", { name: "Add device" }))
    expect(screen.getByTestId("connect-device-dialog")).toBeInTheDocument()
  })

  it("cannot add a device while nothing is reachable yet", async () => {
    relayApi.getRelayStatus.mockResolvedValue(
      relayStatus({
        enabled: true,
        links: [link({ state: "connecting" })],
      })
    )
    mount()
    await waitFor(() => expect(relayApi.getRelayStatus).toHaveBeenCalled())
    await openPopover()
    expect(
      await screen.findByText("Other devices can't reach it right now")
    ).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Add device" })).toBeDisabled()
  })
})
