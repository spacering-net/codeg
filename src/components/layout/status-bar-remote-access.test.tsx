import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import type { WebServerInfo, WebServiceConfig } from "@/lib/api"
import type {
  RelayDevice,
  RelayLinkStatus,
  RelayStatus,
} from "@/lib/remote-access/types"

const api = vi.hoisted(() => ({
  getWebServerStatus: vi.fn<() => Promise<WebServerInfo | null>>(),
  getWebServiceConfig: vi.fn<() => Promise<WebServiceConfig>>(),
  startWebServer: vi.fn<() => Promise<WebServerInfo>>(),
  stopWebServer: vi.fn<() => Promise<void>>(),
  probeWebServicePort: vi.fn(async (port: number) => ({
    port,
    state: "free" as "free" | "occupied" | "unknown",
  })),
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
  setRelayEnabled: vi.fn<(enabled: boolean) => Promise<RelayStatus>>(),
  listRelayDevices: vi.fn<() => Promise<RelayDevice[]>>(),
  listRelayApprovals: vi.fn(async () => []),
  getDirectAccessClients: vi.fn<() => Promise<{ online: number }>>(),
  startRelayPairing: vi.fn(),
  cancelRelayPairing: vi.fn(async () => {}),
}))
vi.mock("@/lib/remote-access/api", () => relayApi)

const handlers = new Map<string, (payload: unknown) => void>()
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn((event: string, handler: (payload: unknown) => void) => {
    handlers.set(event, handler)
    return Promise.resolve(() => {})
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
}))

import { StatusBarRemoteAccess } from "./status-bar-remote-access"
import { srnRegionStatus } from "@/lib/remote-access/testing"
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
    url: "https://relay.spacering.net",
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

function relayStatus(overrides: Partial<RelayStatus> = {}): RelayStatus {
  return {
    enabled: false,
    hostId: null,
    srn: { signedIn: true, needsScope: false, displayName: "me" },
    links: [link({ enabled: false, state: "off" })],
    maxOwnRelays: 5,
    onlineDevices: 0,
    pairing: null,
    srnRegion: srnRegionStatus(),
    ...overrides,
  }
}

function device(overrides: Partial<RelayDevice> = {}): RelayDevice {
  return {
    id: 1,
    name: "iPhone · Safari",
    userAgent: "Mozilla/5.0 (iPhone)",
    pairedAt: 0,
    lastSeenAt: null,
    online: true,
    viaRelayId: "srn",
    lastRelayId: null,
    excludedFrom: [],
    push: false,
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
  await screen.findByText("In remote use")
}

function emit(event: string, payload: unknown = null) {
  return act(async () => {
    handlers.get(event)?.(payload)
  })
}

beforeEach(() => {
  vi.clearAllMocks()
  handlers.clear()
  runtime.desktop = true
  runtime.remote = false
  runtime.embedded = false
  api.getWebServerStatus.mockResolvedValue(null)
  api.getWebServiceConfig.mockResolvedValue(config())
  api.startWebServer.mockResolvedValue(info())
  api.stopWebServer.mockResolvedValue(undefined)
  relayApi.getRelayStatus.mockResolvedValue(relayStatus())
  relayApi.setRelayEnabled.mockResolvedValue(relayStatus({ enabled: true }))
  relayApi.listRelayDevices.mockResolvedValue([])
  relayApi.getDirectAccessClients.mockResolvedValue({ online: 0 })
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
    expect(screen.getByText("You're using it right now")).toBeInTheDocument()
    expect(screen.queryByRole("switch", { name: "Direct access" })).toBeNull()
    expect(
      screen.getByRole("switch", { name: "Relay access" })
    ).toBeInTheDocument()
    expect(api.getWebServerStatus).not.toHaveBeenCalled()
  })

  it("stays neutral while off and turns green while listening", async () => {
    mount()
    await waitFor(() =>
      expect(trigger()).toHaveAttribute("title", "Remote access · off")
    )
    expect(trigger()).toHaveAttribute("data-tone", "idle")

    api.getWebServerStatus.mockResolvedValue(info())
    await emit("web-service://status-changed", { running: true })
    await waitFor(() =>
      expect(trigger()).toHaveAttribute(
        "title",
        "Remote access · direct access on · relay off"
      )
    )
    expect(trigger()).toHaveAttribute("data-tone", "online")
  })

  it("turns yellow when SpaceRing needs a sign-in", async () => {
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
    mount()
    await waitFor(() =>
      expect(trigger()).toHaveAttribute("data-tone", "warning")
    )
    expect(trigger().getAttribute("title")).toContain("needs attention")
    await openPopover()
    expect(screen.getByText("SpaceRing needs sign-in")).toBeInTheDocument()
  })

  it("counts relay devices and direct-access browsers in use", async () => {
    api.getWebServerStatus.mockResolvedValue(info())
    relayApi.getRelayStatus.mockResolvedValue(
      relayStatus({ enabled: true, links: [link()], onlineDevices: 1 })
    )
    relayApi.getDirectAccessClients.mockResolvedValue({ online: 2 })
    relayApi.listRelayDevices.mockResolvedValue([
      device(),
      device({ id: 2, name: "Old laptop", online: false }),
    ])
    mount()
    await waitFor(() => expect(deviceCount()).toHaveTextContent("3"))
    await openPopover()
    expect(await screen.findByText("iPhone · Safari")).toBeInTheDocument()
    expect(screen.getByText("via SpaceRing")).toBeInTheDocument()
    expect(screen.getByText("2 browsers")).toBeInTheDocument()
    expect(screen.queryByText("Old laptop")).toBeNull()

    await emit("web-service://clients-changed", { online: 0 })
    await waitFor(() => expect(deviceCount()).toHaveTextContent("1"))
  })

  it("switches relay access", async () => {
    mount()
    await waitFor(() => expect(relayApi.getRelayStatus).toHaveBeenCalled())
    await openPopover()
    const toggle = screen.getByRole("switch", { name: "Relay access" })
    await waitFor(() => expect(toggle).toBeEnabled())
    fireEvent.click(toggle)
    await waitFor(() =>
      expect(relayApi.setRelayEnabled).toHaveBeenCalledWith(true)
    )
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
    expect(await screen.findByRole("alert")).toHaveTextContent("db locked")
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

  it("shows the bind error and turns yellow when the port is taken", async () => {
    api.getWebServiceConfig.mockResolvedValue(
      config({ host: "127.0.0.1", port: 4000 })
    )
    api.startWebServer.mockRejectedValue({ message: "web_server.port_in_use" })
    mount()
    await waitFor(() => expect(api.getWebServerStatus).toHaveBeenCalled())
    await openPopover()
    fireEvent.click(screen.getByRole("switch", { name: "Direct access" }))
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Port 4000 is already in use"
    )
    expect(screen.getByText("Port 4000 is in use")).toBeInTheDocument()
    expect(trigger()).toHaveAttribute("data-tone", "warning")
  })

  /** Meant to start with Codeg, but something else holds the port. */
  it("turns yellow when auto-start finds its port taken", async () => {
    api.getWebServiceConfig.mockResolvedValue(config({ autoStart: true }))
    api.probeWebServicePort.mockResolvedValue({
      port: 3080,
      state: "occupied",
    })
    mount()
    await waitFor(() =>
      expect(trigger()).toHaveAttribute("data-tone", "warning")
    )
    expect(api.probeWebServicePort).toHaveBeenCalledWith(3080)
  })

  it("opens the Remote access settings page", async () => {
    mount()
    await waitFor(() => expect(api.getWebServerStatus).toHaveBeenCalled())
    await openPopover()
    fireEvent.click(screen.getByRole("button", { name: "Settings" }))
    expect(api.openSettingsWindow).toHaveBeenCalledWith("remote-access")
  })

  it("cannot connect a device while nothing is reachable", async () => {
    mount()
    await waitFor(() => expect(api.getWebServerStatus).toHaveBeenCalled())
    await openPopover()
    expect(
      screen.getByRole("button", { name: "Connect a device" })
    ).toBeDisabled()
  })
})
