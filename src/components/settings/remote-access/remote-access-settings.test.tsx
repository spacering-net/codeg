import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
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
  getSrnInstanceAccount: vi.fn(async () => ({ status: "signedOut" })),
}))
vi.mock("@/lib/api", () => ({
  ...api,
  DEFAULT_WEB_SERVICE_HOST: "0.0.0.0",
  WEB_SERVICE_HOSTS: ["0.0.0.0", "127.0.0.1"],
  WEB_SERVICE_STATUS_CHANGED_EVENT: "web-service://status-changed",
}))

// Unanswered calls resolve to `undefined`, which the page only awaits.
const relayApi = vi.hoisted(() => ({
  setRelaySrnEnabled: vi.fn<(enabled: boolean) => Promise<unknown>>(),
  setRelayUseProxy: vi.fn<(enabled: boolean) => Promise<unknown>>(),
  addOwnRelay: vi.fn<(p: { link: string }) => Promise<unknown>>(),
  updateOwnRelay: vi.fn<(p: unknown) => Promise<unknown>>(),
  removeOwnRelay: vi.fn<(id: string) => Promise<void>>(),
  resetRelayIdentity: vi.fn<() => Promise<unknown>>(),
  renameRelayDevice: vi.fn<(id: number, name: string) => Promise<unknown>>(),
  removeRelayDevice: vi.fn<(id: number) => Promise<void>>(),
  setSrnRegion: vi.fn<(regionId: string) => Promise<unknown>>(),
  refreshSrnRegions: vi.fn<() => Promise<unknown>>(),
  measureSrnRegions: vi.fn<() => Promise<unknown>>(),
  getSrnAccountAutoApprove: vi.fn<() => Promise<boolean>>(),
  setSrnAccountAutoApprove: vi.fn<(enabled: boolean) => Promise<boolean>>(),
  removeDirectDevice: vi.fn<(id: number) => Promise<void>>(),
  removeAllDirectDevices: vi.fn<() => Promise<unknown>>(),
}))
vi.mock("@/lib/remote-access/api", () => relayApi)

const signIn = vi.hoisted(() => ({
  startInstanceSignIn: vi.fn(async () => null),
  reopenInstanceSignIn: vi.fn(async () => null),
  openInstanceConsole: vi.fn(async () => {}),
}))
vi.mock("@/lib/srn-account/instance", () => signIn)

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
  REMOTE_ACCESS_REQUEST_TTL_MS: 5 * 60_000,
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
  isReachedThroughRelay: () => env.embedded,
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
    useProxy: true,
    clockSkewSecs: null,
    onlineDevices: 0,
    pairing: null,
    srnRegion: srnRegionStatus(),
    ...overrides,
  }
}

function page() {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <RemoteAccessSettings />
    </NextIntlClientProvider>
  )
}

function mount() {
  return render(page())
}

/** The status card at the top. */
function statusCard() {
  return screen.getByRole("region", { name: "Remote access status" })
}

/** Opens a row's details (its chevron). */
function expand(name: string) {
  fireEvent.click(screen.getByRole("button", { name }))
}

/** Waits until direct access's status is known (its switch usable). */
async function directKnown() {
  await waitFor(() =>
    expect(
      screen.getByRole("switch", { name: "Direct access" })
    ).not.toBeDisabled()
  )
}

beforeEach(() => {
  vi.clearAllMocks()
  handlers.clear()
  localStorage.clear()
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
  api.probeWebServicePort.mockResolvedValue({ port: 3080, state: "free" })
  relayApi.getSrnAccountAutoApprove.mockResolvedValue(false)
})

describe("RemoteAccessSettings — status card", () => {
  it("with nothing on, offers SpaceRing and direct access", async () => {
    mount()
    await directKnown()

    const card = statusCard()
    expect(card).toHaveTextContent("Remote access isn't on yet")
    // SpaceRing off: no region latencies are measured.
    expect(relayApi.measureSrnRegions).not.toHaveBeenCalled()
    expect(
      within(card).queryByRole("button", { name: "Add device" })
    ).not.toBeInTheDocument()

    fireEvent.click(
      within(card).getByRole("button", { name: "Use direct access" })
    )
    const dialog = await screen.findByRole("alertdialog")
    fireEvent.click(within(dialog).getByRole("button", { name: "Turn on" }))
    await waitFor(() => expect(api.startWebServer).toHaveBeenCalled())
  })

  it("with nothing on, turns SpaceRing on by asking for a region first", async () => {
    relayApi.refreshSrnRegions.mockResolvedValue(relay())
    mount()
    await directKnown()

    fireEvent.click(
      within(statusCard()).getByRole("button", {
        name: "Turn on with SpaceRing relay",
      })
    )
    expect(await screen.findByRole("dialog")).toHaveTextContent(
      "Choose a region"
    )
    expect(relayApi.setRelaySrnEnabled).not.toHaveBeenCalled()
  })

  /** "Turn on with SpaceRing" in the status bar, with no region chosen,
   *  opens this page in the Settings window asking for the region. */
  it("opens the region dialog when the status bar asked for it", async () => {
    relayApi.refreshSrnRegions.mockResolvedValue(relay())
    localStorage.setItem("codeg:relay-choose-srn-region", String(Date.now()))
    mount()
    expect(await screen.findByRole("dialog")).toHaveTextContent(
      "Choose a region"
    )
    // Asked once: not again on the next visit.
    expect(localStorage.getItem("codeg:relay-choose-srn-region")).toBeNull()
  })

  it("opens the region dialog when asked from another window later", async () => {
    relayApi.refreshSrnRegions.mockResolvedValue(relay())
    mount()
    await directKnown()
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument()
    act(() => {
      localStorage.setItem("codeg:relay-choose-srn-region", String(Date.now()))
      window.dispatchEvent(
        new StorageEvent("storage", {
          key: "codeg:relay-choose-srn-region",
          newValue: String(Date.now()),
        })
      )
    })
    expect(await screen.findByRole("dialog")).toHaveTextContent(
      "Choose a region"
    )
  })

  it("ignores a stale ask for the region dialog", async () => {
    localStorage.setItem(
      "codeg:relay-choose-srn-region",
      String(Date.now() - 5 * 60_000)
    )
    mount()
    await directKnown()
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument()
  })

  /** Over the plan's computers: room is made in SpaceRing's console. */
  it("offers SpaceRing's console when the plan has no room for this computer", async () => {
    env.relayStatus = relay({
      links: [
        srnLink({
          enabled: true,
          state: "error",
          error: { code: "srn_host_limit", message: "" },
        }),
      ],
      srnRegion: srnRegionStatus({ selected: "kr", selectedState: "ok" }),
    })
    mount()
    await directKnown()

    const card = statusCard()
    expect(card).toHaveTextContent("SpaceRing relay has stopped")
    fireEvent.click(
      within(card).getByRole("button", { name: "Open SpaceRing console" })
    )
    expect(signIn.openInstanceConsole).toHaveBeenCalledTimes(1)
  })

  it("online through SpaceRing, says through what and how many devices", async () => {
    env.relayStatus = relay({
      links: [srnLink({ enabled: true, state: "online" })],
      onlineDevices: 1,
      srnRegion: srnRegionStatus({
        selected: "jp",
        selectedState: "ok",
        regions: [srnRegion({ id: "jp", name: "Japan", names: {}, rttMs: 82 })],
      }),
    })
    mount()
    await directKnown()

    const card = statusCard()
    expect(card).toHaveTextContent("Reachable from any network")
    expect(card).toHaveTextContent(
      "Through SpaceRing relay (Japan) · 1 device in use"
    )
    fireEvent.click(within(card).getByRole("button", { name: "Add device" }))
    expect(screen.getByTestId("connect-dialog")).toHaveAttribute(
      "data-tab",
      "relay"
    )
  })

  it("says when this computer's clock is far off SpaceRing's", async () => {
    env.relayStatus = relay({
      links: [srnLink({ enabled: true, state: "online" })],
      clockSkewSecs: -905,
    })
    mount()
    await directKnown()

    const skew = within(statusCard()).getByTestId("relay-clock-skew")
    expect(skew).toHaveTextContent(
      "This computer's clock is about 15 min off from SpaceRing's"
    )
  })

  it("says nothing about the clock while it is close enough", async () => {
    env.relayStatus = relay({
      links: [srnLink({ enabled: true, state: "online" })],
    })
    mount()
    await directKnown()

    expect(screen.queryByTestId("relay-clock-skew")).toBeNull()
  })

  it("on direct access only, offers SpaceRing next to Add device", async () => {
    api.getWebServerStatus.mockResolvedValue(info())
    env.clients = 2
    mount()
    await waitFor(() =>
      expect(statusCard()).toHaveTextContent(
        "Only reachable through direct access"
      )
    )
    expect(statusCard()).toHaveTextContent("2 devices in use")
    expect(
      within(statusCard()).getByRole("button", {
        name: "Turn on SpaceRing relay",
      })
    ).toBeInTheDocument()
    fireEvent.click(
      within(statusCard()).getByRole("button", { name: "Add device" })
    )
    expect(screen.getByTestId("connect-dialog")).toHaveAttribute(
      "data-tab",
      "direct"
    )
  })

  it("puts a SpaceRing sign-in that lapsed first, and signs in from there", async () => {
    env.relayStatus = relay({
      srn: { signedIn: false, needsScope: false, displayName: null },
      links: [srnLink({ enabled: true, state: "error" })],
    })
    mount()
    await directKnown()

    const card = statusCard()
    expect(card).toHaveTextContent("SpaceRing relay needs you to sign in again")
    fireEvent.click(within(card).getByRole("button", { name: "Sign in again" }))
    expect(signIn.startInstanceSignIn).toHaveBeenCalledTimes(1)
    // The row offers the same fix instead of its switch.
    expect(
      screen.queryByRole("switch", { name: "SpaceRing relay" })
    ).not.toBeInTheDocument()
  })
})

describe("RemoteAccessSettings — relays", () => {
  it("signed out, signs in right here and then turns SpaceRing on", async () => {
    env.relayStatus = relay({
      srn: { signedIn: false, needsScope: false, displayName: null },
      srnRegion: srnRegionStatus({ selected: "jp", selectedState: "ok" }),
    })
    const view = mount()

    expect(screen.getByText("Sign in to SpaceRing to use it")).toBeVisible()
    expect(
      screen.queryByRole("switch", { name: "SpaceRing relay" })
    ).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: "Sign in and turn on" }))
    expect(signIn.startInstanceSignIn).toHaveBeenCalledTimes(1)
    expect(relayApi.setRelaySrnEnabled).not.toHaveBeenCalled()
    expect(
      await screen.findByText("Finish signing in in the browser")
    ).toBeInTheDocument()

    // The sign-in lands: the relay status says so.
    env.relayStatus = relay({
      srnRegion: srnRegionStatus({ selected: "jp", selectedState: "ok" }),
    })
    view.rerender(page())
    await waitFor(() =>
      expect(relayApi.setRelaySrnEnabled).toHaveBeenCalledWith(true)
    )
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
    fireEvent.click(screen.getByRole("button", { name: "Re-authorize" }))
    expect(signIn.startInstanceSignIn).toHaveBeenCalled()
  })

  it("online through SpaceRing: region and account in its details, and a switch", async () => {
    env.relayStatus = relay({
      links: [
        srnLink({
          enabled: true,
          state: "online",
          tier: "free",
          url: "https://jp-1.relay.codeg.app",
          limits: { hosts: 2, devices: 4, conns: 8, bps: 0 },
        }),
      ],
      srnRegion: srnRegionStatus({
        selected: "jp",
        selectedState: "ok",
        node: "jp-1",
        regions: [srnRegion({ id: "jp", name: "Japan", names: {}, rttMs: 82 })],
      }),
    })
    mount()

    // The region latencies are measured as the page opens.
    expect(relayApi.measureSrnRegions).toHaveBeenCalledTimes(1)
    expect(relayApi.refreshSrnRegions).not.toHaveBeenCalled()
    expect(
      screen.getByRole("switch", { name: "SpaceRing relay" })
    ).toBeChecked()
    expect(screen.getByText("Online · Japan · 82 ms")).toBeInTheDocument()
    expect(screen.queryByText(/jp-1/)).not.toBeInTheDocument()
    expect(
      screen.queryByRole("combobox", { name: "SpaceRing region" })
    ).not.toBeInTheDocument()

    expand("SpaceRing relay settings")
    expect(
      screen.getByRole("combobox", { name: "SpaceRing region" })
    ).toHaveTextContent("Japan · 82 ms")
    expect(
      screen.getByText("xggz · Free · Up to 2 computers, 4 devices each")
    ).toBeInTheDocument()
    fireEvent.click(
      screen.getByRole("button", { name: "Manage in System settings" })
    )
    expect(push).toHaveBeenCalledWith("/settings/system")

    fireEvent.click(screen.getByRole("switch", { name: "SpaceRing relay" }))
    await waitFor(() =>
      expect(relayApi.setRelaySrnEnabled).toHaveBeenCalledWith(false)
    )
    await waitFor(() => expect(env.refreshRelay).toHaveBeenCalled())
  })

  /** Off by default; turning it on says what it costs right beside it. */
  it("lets the SpaceRing account's devices in without asking once turned on", async () => {
    env.relayStatus = relay({
      links: [srnLink({ enabled: true, state: "online", tier: "free" })],
    })
    relayApi.setSrnAccountAutoApprove.mockResolvedValue(true)
    mount()

    expand("SpaceRing relay settings")
    const toggle = screen.getByRole("switch", {
      name: "Devices signed in to the same SpaceRing account don't need confirmation",
    })
    await waitFor(() => expect(toggle).not.toBeDisabled())
    expect(toggle).not.toBeChecked()
    expect(
      screen.getByText(/If someone takes over your SpaceRing account/)
    ).toBeInTheDocument()

    fireEvent.click(toggle)
    await waitFor(() =>
      expect(relayApi.setSrnAccountAutoApprove).toHaveBeenCalledWith(true)
    )
    await waitFor(() => expect(toggle).toBeChecked())
  })

  it("switches whether relays are reached through the network proxy", async () => {
    relayApi.setRelayUseProxy.mockResolvedValue(
      relay({ enabled: false, useProxy: false })
    )
    mount()

    const toggle = screen.getByRole("switch", {
      name: "Reach relays through the network proxy",
    })
    expect(toggle).toBeChecked()
    fireEvent.click(toggle)
    await waitFor(() =>
      expect(relayApi.setRelayUseProxy).toHaveBeenCalledWith(false)
    )
    await waitFor(() => expect(env.refreshRelay).toHaveBeenCalled())
    await waitFor(() => expect(toggle).not.toBeDisabled())
  })

  it("says in words why a self-hosted relay was not added", async () => {
    relayApi.addOwnRelay.mockRejectedValue({
      code: "invalid_input",
      message: "relay rejected the key",
      detail: "key_rejected",
    })
    mount()

    fireEvent.click(
      screen.getByRole("button", { name: "Add self-hosted relay" })
    )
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

  /** A browser signed in as a device confirms with the access token. */
  it("adds a self-hosted relay after confirming with the access token", async () => {
    relayApi.addOwnRelay
      .mockRejectedValueOnce({
        code: "permission_denied",
        message: "This takes the shared access token",
        detail: "shared_token_required",
      })
      .mockResolvedValueOnce({ name: "Home relay" })
    mount()

    fireEvent.click(
      screen.getByRole("button", { name: "Add self-hosted relay" })
    )
    fireEvent.change(screen.getByLabelText("Paste the relay link"), {
      target: { value: "https://relay.example.org/#key=crk_x" },
    })
    fireEvent.click(screen.getByRole("button", { name: "Check and add" }))

    const dialog = await screen.findByRole("dialog")
    expect(dialog).toHaveTextContent(
      enMessages.RemoteAccess.sharedToken.description
    )
    fireEvent.change(
      within(dialog).getByLabelText(enMessages.RemoteAccess.sharedToken.label),
      { target: { value: "shared-secret" } }
    )
    fireEvent.click(
      within(dialog).getByRole("button", {
        name: enMessages.RemoteAccess.sharedToken.confirm,
      })
    )
    await waitFor(() =>
      expect(relayApi.addOwnRelay).toHaveBeenLastCalledWith(
        { link: "https://relay.example.org/#key=crk_x" },
        { authToken: "shared-secret" }
      )
    )
    expect(relayApi.addOwnRelay).toHaveBeenCalledTimes(2)
  })

  it("can't add a self-hosted relay past the limit", () => {
    env.relayStatus = relay({
      links: [srnLink(), ownLink()],
      maxOwnRelays: 1,
    })
    mount()
    expect(
      screen.getByRole("button", { name: "Add self-hosted relay" })
    ).toBeDisabled()
  })

  it("lists each self-hosted relay on its own row, with its problem", () => {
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

    expect(screen.getByRole("switch", { name: "Use Home relay" })).toBeChecked()
    expect(screen.getAllByText("relay.example.com")).toHaveLength(2)
    expect(
      screen.getByText("Access key rejected; paste the relay link again")
    ).toBeInTheDocument()
    expect(screen.getByText("Online · via Home relay")).toBeInTheDocument()
    expect(
      screen.getByText(
        "Only via Home relay, Office relay: over the device limit of SpaceRing relay"
      )
    ).toBeInTheDocument()
  })

  it("switches a self-hosted relay, and deletes it after asking", async () => {
    env.relayStatus = relay({ links: [srnLink(), ownLink()] })
    mount()

    fireEvent.click(screen.getByRole("switch", { name: "Use Home relay" }))
    await waitFor(() =>
      expect(relayApi.updateOwnRelay).toHaveBeenCalledWith({
        id: "own-1",
        enabled: false,
      })
    )

    await userEvent.click(
      screen.getByRole("button", { name: "More for Home relay" })
    )
    await userEvent.click(screen.getByRole("menuitem", { name: "Delete" }))
    const dialog = await screen.findByRole("alertdialog")
    expect(relayApi.removeOwnRelay).not.toHaveBeenCalled()
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }))
    await waitFor(() =>
      expect(relayApi.removeOwnRelay).toHaveBeenCalledWith("own-1")
    )
  })

  it("resets this computer's identity after asking", async () => {
    mount()

    fireEvent.click(screen.getByRole("button", { name: "Reset identity" }))
    const dialog = await screen.findByRole("alertdialog")
    expect(relayApi.resetRelayIdentity).not.toHaveBeenCalled()
    fireEvent.click(within(dialog).getByRole("button", { name: "Reset" }))
    await waitFor(() => expect(relayApi.resetRelayIdentity).toHaveBeenCalled())
  })

  it("has no identity to reset before one exists", () => {
    env.relayStatus = relay({ hostId: null })
    mount()
    expect(
      screen.queryByRole("button", { name: "Reset identity" })
    ).not.toBeInTheDocument()
  })
})

describe("RemoteAccessSettings — direct access", () => {
  it("asks before opening to the local network, then starts", async () => {
    mount()
    await directKnown()

    fireEvent.click(screen.getByRole("switch", { name: "Direct access" }))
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
    await directKnown()
    expand("Direct access settings")
    expect(
      screen.getByRole("combobox", { name: "Listen on" })
    ).toHaveTextContent("This computer only (127.0.0.1)")

    fireEvent.click(screen.getByRole("switch", { name: "Direct access" }))
    await waitFor(() =>
      expect(api.startWebServer).toHaveBeenCalledWith({
        port: 3080,
        host: "127.0.0.1",
        token: "secret",
      })
    )
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument()
  })

  it("shows the address when on, and follows a stop made in another window", async () => {
    api.getWebServerStatus.mockResolvedValue(info())
    mount()
    await waitFor(() =>
      expect(
        screen.getByRole("switch", { name: "Direct access" })
      ).toBeChecked()
    )
    expect(screen.getByText("192.168.1.10:3080")).toBeInTheDocument()

    api.getWebServerStatus.mockResolvedValue(null)
    await act(async () => {
      handlers.get("web-service://status-changed")?.({ running: false })
    })
    await waitFor(() =>
      expect(
        screen.getByRole("switch", { name: "Direct access" })
      ).not.toBeChecked()
    )
  })

  it("says when its port is taken", async () => {
    api.probeWebServicePort.mockResolvedValue({ port: 3080, state: "occupied" })
    mount()
    expect(
      await screen.findByText("Port 3080 is held by another process")
    ).toBeInTheDocument()
  })

  /** A start from elsewhere (the status bar, the restart at launch) uses the
   *  saved token: a new one is saved at once, not after a typing pause the
   *  page may not live to see. */
  it("saves a new token at once while stopped", async () => {
    const view = mount()
    await directKnown()
    expand("Direct access settings")
    api.updateWebServiceConfig.mockClear()

    fireEvent.click(screen.getByRole("button", { name: "Regenerate" }))
    expect(api.updateWebServiceConfig).toHaveBeenCalledWith({
      port: 3080,
      token: expect.stringMatching(/^[0-9a-f]{32}$/),
      host: "0.0.0.0",
    })
    view.unmount()
    expect(api.startWebServer).not.toHaveBeenCalled()
  })

  /** A port still being typed (here invalid) is not saved, and does not
   *  keep a new token — or the address chosen alongside — from being. */
  it("saves a new token and the chosen address despite an invalid port draft", async () => {
    mount()
    await directKnown()
    expand("Direct access settings")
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

    fireEvent.click(screen.getByRole("button", { name: "Regenerate" }))
    expect(api.updateWebServiceConfig).toHaveBeenCalledTimes(1)
    expect(api.updateWebServiceConfig).toHaveBeenCalledWith({
      port: 3080,
      token: expect.stringMatching(/^[0-9a-f]{32}$/),
      host: "127.0.0.1",
    })
  })

  it("saves an edit still waiting for its save when the page goes", async () => {
    const view = mount()
    await directKnown()
    expand("Direct access settings")
    api.updateWebServiceConfig.mockClear()

    fireEvent.change(screen.getByLabelText("Port"), {
      target: { value: "4100" },
    })
    expect(api.updateWebServiceConfig).not.toHaveBeenCalled()
    view.unmount()
    expect(api.updateWebServiceConfig).toHaveBeenCalledWith({
      port: 4100,
      token: "secret",
      host: "0.0.0.0",
    })
  })

  it("asks before a new token replaces the old one, then restarts with it", async () => {
    api.getWebServerStatus.mockResolvedValue(info())
    mount()
    await waitFor(() =>
      expect(
        screen.getByRole("switch", { name: "Direct access" })
      ).toBeChecked()
    )
    expand("Direct access settings")
    expect(screen.getByLabelText("Port")).toBeDisabled()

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

    expect(await screen.findByText("192.168.1.10:3080")).toBeInTheDocument()
    expect(screen.getByText("You're using it right now")).toBeInTheDocument()
    expect(
      screen.queryByRole("switch", { name: "Direct access" })
    ).not.toBeInTheDocument()
    expect(statusCard()).toHaveTextContent("2 devices in use")

    expand("Direct access settings")
    expect(screen.getByText("0.0.0.0:3080")).toBeInTheDocument()
    expect(
      screen.queryByRole("button", { name: "Regenerate" })
    ).not.toBeInTheDocument()
    expect(api.getWebServiceConfig).not.toHaveBeenCalled()
  })

  it("served to a device-token browser: the token is seen on the computer", async () => {
    env.desktop = false
    // The backend leaves the field out, not empty.
    const withoutToken: Partial<WebServerInfo> = info()
    delete withoutToken.token
    api.getWebServerStatus.mockResolvedValue(withoutToken as WebServerInfo)
    mount()
    await screen.findByText("192.168.1.10:3080")
    expand("Direct access settings")

    expect(
      screen.getByText("View the access token on this computer")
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
