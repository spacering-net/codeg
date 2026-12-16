import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import type { WebServerInfo, WebServiceConfig } from "@/lib/api"
import { srnRegion, srnRegionStatus } from "@/lib/remote-access/testing"
import type {
  DirectDevice,
  RelayDevice,
  RelayLinkStatus,
  RelayStatus,
} from "@/lib/remote-access/types"

const api = vi.hoisted(() => ({
  getWebServerStatus: vi.fn<() => Promise<WebServerInfo | null>>(),
  getWebServiceConfig: vi.fn<() => Promise<WebServiceConfig>>(),
  updateWebServiceConfig: vi.fn(async (c: WebServiceConfig) => c),
  startWebServer: vi.fn<(p?: unknown) => Promise<WebServerInfo>>(),
  stopWebServer: vi.fn<() => Promise<void>>(),
  probeWebServicePort: vi.fn(async () => ({ port: 3080, state: "free" })),
}))
vi.mock("@/lib/api", () => ({
  ...api,
  DEFAULT_WEB_SERVICE_HOST: "0.0.0.0",
  WEB_SERVICE_HOSTS: ["0.0.0.0", "127.0.0.1"],
  WEB_SERVICE_STATUS_CHANGED_EVENT: "web-service://status-changed",
}))

// Unanswered calls resolve to `undefined`, which the page only awaits.
const relayApi = vi.hoisted(() => ({
  setRelayEnabled: vi.fn<(enabled: boolean) => Promise<unknown>>(),
  setRelaySrnEnabled: vi.fn<(enabled: boolean) => Promise<unknown>>(),
  addOwnRelay: vi.fn<(p: { link: string }) => Promise<unknown>>(),
  updateOwnRelay: vi.fn<(p: unknown) => Promise<unknown>>(),
  removeOwnRelay: vi.fn<(id: string) => Promise<void>>(),
  resetRelayIdentity: vi.fn<() => Promise<unknown>>(),
  renameRelayDevice: vi.fn<(id: number, name: string) => Promise<unknown>>(),
  removeRelayDevice: vi.fn<(id: number) => Promise<void>>(),
  setSrnRegion: vi.fn<(regionId: string) => Promise<unknown>>(),
  refreshSrnRegions: vi.fn<() => Promise<unknown>>(),
  removeDirectDevice: vi.fn<(id: number) => Promise<void>>(),
  removeAllDirectDevices: vi.fn<() => Promise<unknown>>(),
}))
vi.mock("@/lib/remote-access/api", () => relayApi)

const env = vi.hoisted(() => ({
  desktop: true,
  ui: true,
  embedded: false,
  relayStatus: undefined as RelayStatus | null | undefined,
  devices: [] as RelayDevice[],
  directDevices: [] as DirectDevice[] | null | undefined,
  clients: 0 as number | undefined,
  refreshRelay: vi.fn(async () => {}),
  refreshDevices: vi.fn(async () => {}),
  refreshDirectDevices: vi.fn(async () => {}),
}))
vi.mock("@/lib/remote-access/use-remote-access", () => ({
  hasRemoteAccessUi: () => env.ui,
  useRelayStatus: () => ({
    status: env.relayStatus,
    refresh: env.refreshRelay,
  }),
  useRelayDevices: () => ({
    devices: env.devices,
    refresh: env.refreshDevices,
  }),
  useDirectDevices: () => ({
    devices: env.directDevices,
    refresh: env.refreshDirectDevices,
  }),
  useDirectAccessClients: () => env.clients,
}))
vi.mock("@/lib/relay/embedded", () => ({
  isRelayEmbedded: () => env.embedded,
}))
vi.mock("@/lib/transport", () => ({
  isDesktop: () => env.desktop,
}))
vi.mock("@/components/remote-access/connect-device-dialog", () => ({
  ConnectDeviceDialog(props: { open: boolean; defaultTab?: string }) {
    if (!props.open) return null
    return <div data-testid="connect-dialog" data-tab={props.defaultTab} />
  },
}))

const handlers = new Map<string, (p: unknown) => void>()
vi.mock("@/lib/platform", () => ({
  openUrl: vi.fn(),
  subscribe: vi.fn((event: string, handler: (p: unknown) => void) => {
    handlers.set(event, handler)
    return Promise.resolve(() => {})
  }),
}))
const push = vi.hoisted(() => vi.fn())
vi.mock("next/navigation", () => ({
  useRouter: () => ({ push }),
}))
const toast = vi.hoisted(() => ({ error: vi.fn(), success: vi.fn() }))
vi.mock("sonner", () => ({ toast }))

import { RemoteAccessSettings } from "./remote-access-settings"
import enMessages from "@/i18n/messages/en.json"

function info(overrides: Partial<WebServerInfo> = {}): WebServerInfo {
  return {
    port: 3080,
    token: "secret",
    addresses: ["http://127.0.0.1:3080", "http://192.168.1.10:3080"],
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

function srnLink(overrides: Partial<RelayLinkStatus> = {}): RelayLinkStatus {
  return {
    id: "srn",
    kind: "srn",
    name: "SpaceRing",
    url: null,
    enabled: false,
    state: "off",
    error: null,
    limits: null,
    tier: null,
    region: null,
    shell: true,
    ...overrides,
  }
}

function ownLink(overrides: Partial<RelayLinkStatus> = {}): RelayLinkStatus {
  return {
    id: "own-1",
    kind: "own",
    name: "Home relay",
    url: "https://relay.example.com",
    enabled: true,
    state: "online",
    error: null,
    limits: { hosts: 0, devices: 64, conns: 0, bps: 0 },
    tier: null,
    region: null,
    shell: true,
    ...overrides,
  }
}

function relay(overrides: Partial<RelayStatus> = {}): RelayStatus {
  return {
    enabled: true,
    hostId: "abcdefghijklmnopqrstuvwxyz",
    srn: { signedIn: true, needsScope: false, displayName: "xggz" },
    links: [srnLink()],
    maxOwnRelays: 5,
    onlineDevices: 0,
    pairing: null,
    srnRegion: srnRegionStatus(),
    ...overrides,
  }
}

function mount() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <RemoteAccessSettings />
    </NextIntlClientProvider>
  )
}

function switchNamed(name: string) {
  return screen.getByRole("switch", { name })
}

beforeEach(() => {
  vi.clearAllMocks()
  handlers.clear()
  env.desktop = true
  env.ui = true
  env.embedded = false
  env.relayStatus = relay({ enabled: false })
  env.devices = []
  env.directDevices = []
  env.clients = 0
  api.getWebServerStatus.mockResolvedValue(null)
  api.getWebServiceConfig.mockResolvedValue(config())
  api.startWebServer.mockResolvedValue(info())
  api.stopWebServer.mockResolvedValue(undefined)
})

describe("RemoteAccessSettings — relay access", () => {
  it("with relay access off, waits for the switch and nothing is reachable", async () => {
    mount()
    await waitFor(() => expect(api.getWebServerStatus).toHaveBeenCalled())

    expect(switchNamed("Relay access")).not.toBeChecked()
    expect(
      screen.getByText(
        "Turn on Relay access to pair a phone or another computer by scanning a code."
      )
    ).toBeInTheDocument()
    expect(
      screen.getByText("Other devices can't reach this computer right now")
    ).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: "Connect a device" })
    ).toBeDisabled()

    fireEvent.click(switchNamed("Relay access"))
    await waitFor(() =>
      expect(relayApi.setRelayEnabled).toHaveBeenCalledWith(true)
    )
    await waitFor(() => expect(env.refreshRelay).toHaveBeenCalled())
  })

  it("signed out of SpaceRing, offers sign-in through the account settings", () => {
    env.relayStatus = relay({
      srn: { signedIn: false, needsScope: false, displayName: null },
    })
    mount()

    expect(
      screen.getByText("Sign in to your SpaceRing account to use it")
    ).toBeInTheDocument()
    expect(
      screen.queryByRole("switch", { name: "SpaceRing relay" })
    ).not.toBeInTheDocument()
    fireEvent.click(
      screen.getByRole("button", { name: "Sign in to SpaceRing" })
    )
    expect(push).toHaveBeenCalledWith("/settings/account")
  })

  it("signed in without the relay scope, asks to re-authorize", () => {
    env.relayStatus = relay({
      srn: { signedIn: true, needsScope: true, displayName: "xggz" },
    })
    mount()

    expect(
      screen.getByText(
        "Signed in as xggz, but not yet authorized to use the relay"
      )
    ).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: "Re-authorize" })
    ).toBeInTheDocument()
  })

  it("online through SpaceRing, shows region and plan and opens pairing", async () => {
    env.relayStatus = relay({
      links: [
        srnLink({
          enabled: true,
          state: "online",
          tier: "free",
          url: "https://jp-1.relay.spacering.net",
          limits: { hosts: 2, devices: 4, conns: 8, bps: 0 },
        }),
      ],
      onlineDevices: 1,
      srnRegion: srnRegionStatus({
        selected: "jp",
        selectedState: "ok",
        node: "jp-1",
        regions: [
          srnRegion({ id: "jp", name: "Japan", names: {}, rttMs: 82 }),
        ],
      }),
    })
    mount()

    expect(switchNamed("SpaceRing relay")).toBeChecked()
    expect(
      screen.getByText("Online · Free: 2 computers, 4 devices each")
    ).toBeInTheDocument()
    expect(screen.getByText("SpaceRing relay · Japan")).toBeInTheDocument()
    expect(screen.queryByText(/jp-1/)).not.toBeInTheDocument()
    expect(
      screen.getByText("Reachable through 1 channel · 1 device online")
    ).toBeInTheDocument()

    fireEvent.click(screen.getByRole("button", { name: "Connect a device" }))
    expect(screen.getByTestId("connect-dialog")).toHaveAttribute(
      "data-tab",
      "relay"
    )

    fireEvent.click(switchNamed("SpaceRing relay"))
    await waitFor(() =>
      expect(relayApi.setRelaySrnEnabled).toHaveBeenCalledWith(false)
    )
  })

  it("says in words why a self-hosted relay was not added", async () => {
    relayApi.addOwnRelay.mockRejectedValue({
      code: "invalid_input",
      message: "relay rejected the key",
      detail: "key_rejected",
    })
    env.relayStatus = relay()
    mount()

    fireEvent.click(screen.getByRole("button", { name: "Add relay" }))
    fireEvent.change(screen.getByLabelText("Paste the relay link"), {
      target: { value: "https://relay.example.org/#key=crk_x" },
    })
    fireEvent.click(screen.getByRole("button", { name: "Check and add" }))

    expect(
      await screen.findByText(
        "The relay rejected the access key. Copy the link it printed again."
      )
    ).toBeInTheDocument()
    expect(relayApi.addOwnRelay).toHaveBeenCalledWith({
      link: "https://relay.example.org/#key=crk_x",
    })
  })

  it("shows a self-hosted relay's problem and a device's per-relay limit", () => {
    env.relayStatus = relay({
      links: [
        srnLink({ enabled: true, state: "online" }),
        ownLink(),
        ownLink({
          id: "own-2",
          name: "Office relay",
          state: "error",
          error: { code: "key_rejected", message: "" },
        }),
      ],
      onlineDevices: 1,
    })
    env.devices = [
      {
        id: 7,
        name: "iPhone · Safari",
        userAgent: "Mozilla/5.0 (iPhone)",
        pairedAt: Date.UTC(2026, 11, 15),
        lastSeenAt: Date.now(),
        online: true,
        viaRelayId: "own-1",
        lastRelayId: null,
        excludedFrom: [{ relayId: "srn", reason: "over_limit" }],
        push: false,
      },
    ]
    mount()

    expect(
      screen.getByText("Access key rejected; paste the relay link again")
    ).toBeInTheDocument()
    expect(screen.getByText("iPhone · Safari")).toBeInTheDocument()
    expect(
      screen.getByText(
        "Only via Home relay, Office relay: over the device limit of SpaceRing relay"
      )
    ).toBeInTheDocument()
  })
})

describe("RemoteAccessSettings — direct access", () => {
  it("asks before opening to the local network, then starts", async () => {
    mount()
    const toggle = switchNamed("Direct access")
    await waitFor(() => expect(toggle).not.toBeDisabled())

    fireEvent.click(toggle)
    const dialog = await screen.findByRole("alertdialog")
    expect(
      within(dialog).getByText("Open Codeg to the local network?")
    ).toBeInTheDocument()
    expect(api.startWebServer).not.toHaveBeenCalled()

    fireEvent.click(within(dialog).getByRole("button", { name: "Turn on" }))
    await waitFor(() =>
      expect(api.startWebServer).toHaveBeenCalledWith({
        port: 3080,
        host: "0.0.0.0",
        token: "secret",
      })
    )
  })

  it("starts a loopback-only service without asking", async () => {
    api.getWebServiceConfig.mockResolvedValue(config({ host: "127.0.0.1" }))
    mount()
    await screen.findByText("This computer only (127.0.0.1)")
    fireEvent.click(switchNamed("Direct access"))
    await waitFor(() =>
      expect(api.startWebServer).toHaveBeenCalledWith({
        port: 3080,
        host: "127.0.0.1",
        token: "secret",
      })
    )
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument()
  })

  it("follows a stop made in another window", async () => {
    api.getWebServerStatus.mockResolvedValue(info())
    mount()
    await waitFor(() => expect(switchNamed("Direct access")).toBeChecked())

    api.getWebServerStatus.mockResolvedValue(null)
    await act(async () => {
      handlers.get("web-service://status-changed")?.({ running: false })
    })
    await waitFor(() => expect(switchNamed("Direct access")).not.toBeChecked())
  })

  /** A start from elsewhere (the status bar, auto-start) uses the saved
   *  token: a new one is saved at once, not after a typing pause the page
   *  may not live to see. */
  it("saves a new token at once while stopped", async () => {
    const view = mount()
    await waitFor(() => expect(switchNamed("Direct access")).not.toBeDisabled())
    api.updateWebServiceConfig.mockClear()

    fireEvent.click(screen.getByRole("button", { name: "Regenerate" }))
    expect(api.updateWebServiceConfig).toHaveBeenCalledWith(
      expect.objectContaining({
        token: expect.stringMatching(/^[0-9a-f]{32}$/),
      })
    )
    view.unmount()
    expect(api.startWebServer).not.toHaveBeenCalled()
  })

  it("saves the auto-start switch at once", async () => {
    mount()
    await waitFor(() => expect(switchNamed("Direct access")).not.toBeDisabled())
    api.updateWebServiceConfig.mockClear()

    fireEvent.click(switchNamed("Start with Codeg"))
    expect(api.updateWebServiceConfig).toHaveBeenCalledWith({
      port: 3080,
      token: "secret",
      autoStart: true,
      host: "0.0.0.0",
    })
  })

  /** A port still being typed (here invalid) is not saved, and does not
   *  keep a new token or the auto-start switch from being saved. */
  it("saves a new token at once despite an invalid port draft", async () => {
    mount()
    await waitFor(() => expect(switchNamed("Direct access")).not.toBeDisabled())
    fireEvent.change(screen.getByLabelText("Port"), {
      target: { value: "99999" },
    })
    api.updateWebServiceConfig.mockClear()

    fireEvent.click(screen.getByRole("button", { name: "Regenerate" }))
    expect(api.updateWebServiceConfig).toHaveBeenCalledTimes(1)
    expect(api.updateWebServiceConfig).toHaveBeenCalledWith({
      port: 3080,
      token: expect.stringMatching(/^[0-9a-f]{32}$/),
      autoStart: false,
      host: "0.0.0.0",
    })
  })

  it("saves the auto-start switch at once despite an invalid port draft", async () => {
    mount()
    await waitFor(() => expect(switchNamed("Direct access")).not.toBeDisabled())
    fireEvent.change(screen.getByLabelText("Port"), {
      target: { value: "" },
    })
    api.updateWebServiceConfig.mockClear()

    fireEvent.click(switchNamed("Start with Codeg"))
    expect(api.updateWebServiceConfig).toHaveBeenCalledTimes(1)
    expect(api.updateWebServiceConfig).toHaveBeenCalledWith({
      port: 3080,
      token: "secret",
      autoStart: true,
      host: "0.0.0.0",
    })
  })

  /** Only the invalid port stays behind: the address chosen alongside is
   *  saved with the switch, or Codeg would start on the old one. */
  it("saves the chosen address with the switch despite an invalid port draft", async () => {
    mount()
    await waitFor(() => expect(switchNamed("Direct access")).not.toBeDisabled())
    fireEvent.change(screen.getByLabelText("Port"), {
      target: { value: "" },
    })
    fireEvent.keyDown(screen.getByRole("combobox", { name: "Listen on" }), {
      key: "Enter",
    })
    fireEvent.click(
      within(screen.getByRole("listbox")).getByRole("option", {
        name: "This computer only (127.0.0.1)",
      })
    )
    api.updateWebServiceConfig.mockClear()

    fireEvent.click(switchNamed("Start with Codeg"))
    expect(api.updateWebServiceConfig).toHaveBeenCalledWith({
      port: 3080,
      token: "secret",
      autoStart: true,
      host: "127.0.0.1",
    })
  })

  it("saves an edit still waiting for its save when the page goes", async () => {
    const view = mount()
    await waitFor(() => expect(switchNamed("Direct access")).not.toBeDisabled())
    api.updateWebServiceConfig.mockClear()

    fireEvent.change(screen.getByLabelText("Port"), {
      target: { value: "4100" },
    })
    expect(api.updateWebServiceConfig).not.toHaveBeenCalled()
    view.unmount()
    expect(api.updateWebServiceConfig).toHaveBeenCalledWith(
      expect.objectContaining({ port: 4100 })
    )
  })

  it("asks before a new token replaces the old one, then restarts with it", async () => {
    api.getWebServerStatus.mockResolvedValue(info())
    mount()
    await waitFor(() => expect(switchNamed("Direct access")).toBeChecked())

    fireEvent.click(screen.getByRole("button", { name: "Regenerate" }))
    const dialog = await screen.findByRole("alertdialog")
    expect(dialog).toHaveTextContent("Devices already added are not affected")
    fireEvent.click(within(dialog).getByRole("button", { name: "Regenerate" }))

    await waitFor(() =>
      expect(api.startWebServer).toHaveBeenCalledWith({
        port: 3080,
        host: "0.0.0.0",
        token: expect.not.stringMatching(/^secret$/),
      })
    )
    expect(api.stopWebServer).toHaveBeenCalled()
  })
})

describe("RemoteAccessSettings — where it runs", () => {
  it("served: direct access carries the page, so it is only shown", async () => {
    env.desktop = false
    env.clients = 2
    api.getWebServerStatus.mockResolvedValue(info())
    mount()

    expect(await screen.findByText("0.0.0.0:3080")).toBeInTheDocument()
    expect(screen.getByText("You're using it right now")).toBeInTheDocument()
    expect(
      screen.queryByRole("switch", { name: "Direct access" })
    ).not.toBeInTheDocument()
    expect(
      screen.queryByRole("button", { name: "Regenerate token" })
    ).not.toBeInTheDocument()
    expect(
      screen.getByText("Reachable through 1 channel · 2 devices online")
    ).toBeInTheDocument()
    expect(api.getWebServiceConfig).not.toHaveBeenCalled()
  })

  it("served to a device-token browser: the token is seen on the computer", async () => {
    env.desktop = false
    // The backend leaves the field out, not empty.
    const withoutToken: Partial<WebServerInfo> = info()
    delete withoutToken.token
    api.getWebServerStatus.mockResolvedValue(withoutToken as WebServerInfo)
    mount()

    expect(
      await screen.findByText("View the access token on this computer")
    ).toBeInTheDocument()
    expect(screen.queryByLabelText("Access token")).not.toBeInTheDocument()
  })

  it("inside a relay's Shell: says to manage it on the computer", () => {
    env.embedded = true
    env.ui = false
    env.desktop = false
    mount()

    expect(screen.getByText("Manage it on the computer")).toBeInTheDocument()
    expect(screen.queryAllByRole("switch")).toHaveLength(0)
    expect(api.getWebServerStatus).not.toHaveBeenCalled()
  })
})
