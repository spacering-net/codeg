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
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { WebServerInfo, WebServiceConfig } from "@/lib/api"
import type {
  RelayApprovalRequest,
  RelayLinkStatus,
  RelayPairing,
  RelayStatus,
} from "@/lib/remote-access/types"
import { srnRegion, srnRegionStatus } from "@/lib/remote-access/testing"

const relayApi = vi.hoisted(() => ({
  getRelayStatus: vi.fn<() => Promise<RelayStatus>>(),
  startRelayPairing: vi.fn<(holder: string) => Promise<RelayPairing>>(),
  cancelRelayPairing: vi.fn<(holder: string) => Promise<void>>(),
  listRelayDevices: vi.fn(async () => []),
  listRelayApprovals: vi.fn<() => Promise<RelayApprovalRequest[]>>(),
  decideRelayApproval: vi.fn<(id: string, allow: boolean) => Promise<void>>(),
  getDirectAccessClients: vi.fn(async () => ({ online: 0 })),
}))
vi.mock("@/lib/remote-access/api", () => relayApi)

const api = vi.hoisted(() => ({
  getWebServerStatus: vi.fn<() => Promise<WebServerInfo | null>>(),
  getWebServiceConfig: vi.fn<() => Promise<WebServiceConfig>>(),
  startWebServer: vi.fn<(p?: unknown) => Promise<WebServerInfo>>(),
  openSettingsWindow: vi.fn(async () => {}),
}))
vi.mock("@/lib/api", () => ({
  ...api,
  WEB_SERVICE_STATUS_CHANGED_EVENT: "web-service://status-changed",
  WEB_SERVICE_HOSTS: ["0.0.0.0", "127.0.0.1"],
  DEFAULT_WEB_SERVICE_HOST: "0.0.0.0",
}))

/** Every subscriber of each event (several hooks follow the same one). */
const handlers = new Map<string, Set<(payload: unknown) => void>>()
function emit(event: string, payload: unknown = null) {
  for (const handler of handlers.get(event) ?? []) handler(payload)
}
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn((event: string, handler: (payload: unknown) => void) => {
    const set = handlers.get(event) ?? new Set()
    set.add(handler)
    handlers.set(event, set)
    return Promise.resolve(() => set.delete(handler))
  }),
  onTransportReconnect: () => null,
}))
const runtime = vi.hoisted(() => ({ desktop: true }))
vi.mock("@/lib/transport", () => ({
  isDesktop: () => runtime.desktop,
  isRemoteDesktopMode: () => false,
}))
vi.mock("@/lib/relay/embedded", () => ({ isRelayEmbedded: () => false }))
vi.mock("next/navigation", () => ({ usePathname: () => "/workspace" }))
// The code itself is the library's business; what it encodes is ours.
vi.mock("qrcode.react", () => ({
  QRCodeSVG: ({
    value,
    role,
    "aria-label": label,
  }: {
    value: string
    role?: string
    "aria-label"?: string
  }) => (
    <div data-testid="qr" data-value={value} role={role} aria-label={label} />
  ),
}))

import { ConnectDeviceDialog } from "./connect-device-dialog"
import { RemoteAccessApprovalHost } from "./approval-host"
import { resetAnsweredApprovals } from "./approval-queue"
import enMessages from "@/i18n/messages/en.json"

const LINK = "https://relay.codeg.app/#pair=one"
const NEXT_LINK = "https://relay.codeg.app/#pair=two"
const OFFICE_LINK = "https://relay.office.example/#pair=one"
/** A link as the dialog shows it: with the app's language for the Shell. */
const shown = (link: string) => link.replace("/#", "/?hl=en#")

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

function relayStatus(overrides: Partial<RelayStatus> = {}): RelayStatus {
  return {
    enabled: true,
    hostId: "h1",
    srn: { signedIn: true, needsScope: false, displayName: "me" },
    links: [link()],
    maxOwnRelays: 5,
    clockSkewSecs: null,
    onlineDevices: 0,
    pairing: null,
    srnRegion: srnRegionStatus(),
    ...overrides,
  }
}

function pairing(overrides: Partial<RelayPairing> = {}): RelayPairing {
  return {
    link: LINK,
    alternatives: [],
    expiresAt: Date.now() + 300_000,
    ...overrides,
  }
}

function approval(
  id: string,
  overrides: Partial<RelayApprovalRequest> = {}
): RelayApprovalRequest {
  return {
    id,
    deviceName: `Phone ${id}`,
    userAgent: "Mozilla/5.0 (iPhone)",
    relayId: "srn",
    relayName: "SpaceRing",
    sas: "482913",
    expiresAt: Date.now() + 300_000,
    noCapacity: false,
    ...overrides,
  }
}

function mount(open = true, onOpenChange: (open: boolean) => void = () => {}) {
  const tree = (next: boolean) => (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ConnectDeviceDialog open={next} onOpenChange={onOpenChange} />
    </NextIntlClientProvider>
  )
  const view = render(tree(open))
  return {
    ...view,
    setOpen(next: boolean) {
      view.rerender(tree(next))
    },
  }
}

/** Lets pending reads land. */
async function flush() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
}

function qrValue() {
  return screen.getByTestId("qr").getAttribute("data-value")
}

const TITLE = "Add device"
const ASK = "Add this device?"

beforeEach(() => {
  vi.clearAllMocks()
  handlers.clear()
  resetAnsweredApprovals()
  localStorage.clear()
  runtime.desktop = true
  relayApi.getRelayStatus.mockResolvedValue(relayStatus())
  relayApi.startRelayPairing.mockImplementation(async () => pairing())
  relayApi.cancelRelayPairing.mockResolvedValue(undefined)
  relayApi.listRelayApprovals.mockResolvedValue([])
  relayApi.decideRelayApproval.mockResolvedValue(undefined)
  api.getWebServerStatus.mockResolvedValue(null)
  api.getWebServiceConfig.mockResolvedValue({
    token: null,
    port: null,
    autoStart: false,
    host: "0.0.0.0",
  })
})

afterEach(() => {
  vi.useRealTimers()
})

describe("ConnectDeviceDialog", () => {
  it("arms a pairing when opened and shows its link", async () => {
    mount()
    await waitFor(() => expect(qrValue()).toBe(shown(LINK)))
    expect(relayApi.startRelayPairing).toHaveBeenCalledTimes(1)
    // Named for a screen reader.
    expect(
      screen.getByRole("img", {
        name: enMessages.RemoteAccess.connect.qrPairingLabel,
      })
    ).toBe(screen.getByTestId("qr"))
    expect(screen.getByText(TITLE)).toBeInTheDocument()
    expect(screen.getByText("Waiting for a scan…")).toBeInTheDocument()
    expect(screen.getByText("New code in 5:00")).toBeInTheDocument()
    // The first step is the one under way.
    expect(screen.getByText("Scan the QR code").closest("li")).toHaveAttribute(
      "aria-current",
      "step"
    )
    // One relay: nothing to choose.
    expect(screen.queryByRole("combobox")).toBeNull()
    expect(screen.getByRole("button", { name: "Copy link" })).toBeVisible()
  })

  it("lets go of pairing when closed, under the holder it started with", async () => {
    const view = mount()
    await waitFor(() => expect(qrValue()).toBe(shown(LINK)))
    const holder = relayApi.startRelayPairing.mock.calls[0][0]
    expect(holder).toMatch(/^[A-Za-z0-9_-]{1,64}$/)
    view.setOpen(false)
    await waitFor(() =>
      expect(relayApi.cancelRelayPairing).toHaveBeenCalledTimes(1)
    )
    expect(relayApi.cancelRelayPairing).toHaveBeenCalledWith(holder)
  })

  /** Pairing is one for the whole computer: dialogs in several windows hold
   *  it under their own ids and share its code; it closes with the last. */
  it("shares one pairing between dialogs; only the last close ends it", async () => {
    const shared = pairing()
    const holders = new Set<string>()
    relayApi.startRelayPairing.mockImplementation(async (holder) => {
      holders.add(holder)
      return shared
    })
    relayApi.cancelRelayPairing.mockImplementation(async (holder) => {
      holders.delete(holder)
    })
    const first = mount()
    const second = mount()
    await waitFor(() => expect(screen.getAllByTestId("qr")).toHaveLength(2))
    expect(
      screen.getAllByTestId("qr").map((qr) => qr.getAttribute("data-value"))
    ).toEqual([shown(LINK), shown(LINK)])
    const [[a], [b]] = relayApi.startRelayPairing.mock.calls
    expect(a).not.toBe(b)
    expect(holders).toEqual(new Set([a, b]))

    first.setOpen(false)
    await waitFor(() =>
      expect(relayApi.cancelRelayPairing).toHaveBeenCalledWith(a)
    )
    expect(holders).toEqual(new Set([b]))
    expect(qrValue()).toBe(shown(LINK))

    second.setOpen(false)
    await waitFor(() => expect(holders.size).toBe(0))
    expect(relayApi.cancelRelayPairing).toHaveBeenCalledTimes(2)
  })

  it("renews its hold while open", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const shared = pairing()
    relayApi.startRelayPairing.mockResolvedValue(shared)
    const view = mount()
    await waitFor(() => expect(qrValue()).toBe(shown(LINK)))
    const holder = relayApi.startRelayPairing.mock.calls[0][0]

    await act(async () => {
      vi.advanceTimersByTime(120_000)
    })
    expect(relayApi.startRelayPairing).toHaveBeenCalledTimes(2)
    expect(relayApi.startRelayPairing).toHaveBeenLastCalledWith(holder)
    expect(qrValue()).toBe(shown(LINK))

    view.setOpen(false)
    await waitFor(() =>
      expect(relayApi.cancelRelayPairing).toHaveBeenCalledWith(holder)
    )
    await act(async () => {
      vi.advanceTimersByTime(240_000)
    })
    expect(relayApi.startRelayPairing).toHaveBeenCalledTimes(2)
  })

  it("opens pairing again when the status says it closed", async () => {
    const ours = pairing()
    relayApi.startRelayPairing
      .mockResolvedValueOnce(ours)
      .mockResolvedValue(
        pairing({ link: NEXT_LINK, expiresAt: ours.expiresAt + 1_000 })
      )
    mount()
    await waitFor(() => expect(qrValue()).toBe(shown(LINK)))

    relayApi.getRelayStatus.mockResolvedValue(relayStatus({ pairing: ours }))
    await act(async () => emit("relay://status-changed"))
    await flush()
    expect(qrValue()).toBe(shown(LINK))
    expect(relayApi.startRelayPairing).toHaveBeenCalledTimes(1)

    relayApi.getRelayStatus.mockResolvedValue(relayStatus())
    await act(async () => emit("relay://status-changed"))
    await waitFor(() => expect(qrValue()).toBe(shown(NEXT_LINK)))
    expect(relayApi.startRelayPairing).toHaveBeenCalledTimes(2)
  })

  it("lets go again when a start answers after it closed", async () => {
    let resolveStart!: (p: RelayPairing) => void
    relayApi.startRelayPairing.mockImplementation(
      () => new Promise((resolve) => (resolveStart = resolve))
    )
    const view = mount()
    await waitFor(() => expect(relayApi.startRelayPairing).toHaveBeenCalled())
    const holder = relayApi.startRelayPairing.mock.calls[0][0]
    view.setOpen(false)
    await waitFor(() =>
      expect(relayApi.cancelRelayPairing).toHaveBeenCalledTimes(1)
    )

    await act(async () => resolveStart(pairing()))
    await waitFor(() =>
      expect(relayApi.cancelRelayPairing).toHaveBeenCalledTimes(2)
    )
    expect(relayApi.cancelRelayPairing).toHaveBeenNthCalledWith(2, holder)
  })

  it("counts down, then offers a new code once expired", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    // Renewals answer with the same pairing.
    relayApi.startRelayPairing.mockResolvedValue(pairing())
    mount()
    await waitFor(() => expect(qrValue()).toBe(shown(LINK)))

    await act(async () => {
      vi.advanceTimersByTime(65_000)
    })
    expect(screen.getByText(/New code in 3:5\d/)).toBeInTheDocument()

    await act(async () => {
      vi.advanceTimersByTime(240_000)
    })
    // On the code and in the footer.
    expect(screen.getAllByText("QR code expired")).toHaveLength(2)
    expect(screen.queryByText("Waiting for a scan…")).toBeNull()

    relayApi.startRelayPairing.mockImplementation(async () =>
      pairing({ link: NEXT_LINK })
    )
    const calls = relayApi.startRelayPairing.mock.calls.length
    fireEvent.click(screen.getByRole("button", { name: "Regenerate" }))
    await waitFor(() => expect(qrValue()).toBe(shown(NEXT_LINK)))
    expect(relayApi.startRelayPairing).toHaveBeenCalledTimes(calls + 1)
    expect(screen.queryByText("QR code expired")).toBeNull()
  })

  /** After a scan (or on expiry) the backend arms a fresh secret itself and
   *  announces it: the code follows without asking again. */
  it("takes a secret the backend armed after its own", async () => {
    mount()
    await waitFor(() => expect(qrValue()).toBe(shown(LINK)))

    relayApi.getRelayStatus.mockResolvedValue(
      relayStatus({
        pairing: pairing({
          link: NEXT_LINK,
          expiresAt: Date.now() + 301_000,
        }),
      })
    )
    await act(async () => emit("relay://status-changed"))
    await waitFor(() => expect(qrValue()).toBe(shown(NEXT_LINK)))
    expect(relayApi.startRelayPairing).toHaveBeenCalledTimes(1)
  })

  it("opens the same secret through another relay", async () => {
    const user = userEvent.setup()
    relayApi.getRelayStatus.mockResolvedValue(
      relayStatus({
        links: [
          link(),
          link({
            id: "own-1",
            kind: "own",
            name: "Office relay",
            url: "https://relay.office.example",
            tier: null,
          }),
        ],
        srnRegion: srnRegionStatus({
          selected: "kr",
          selectedState: "ok",
          regions: [srnRegion({ id: "kr", name: "Korea", names: {} })],
        }),
      })
    )
    relayApi.startRelayPairing.mockImplementation(async () =>
      pairing({
        alternatives: [
          { relayId: "own-1", relayName: "Office relay", url: OFFICE_LINK },
        ],
      })
    )
    mount()
    await waitFor(() => expect(qrValue()).toBe(shown(LINK)))
    const chooser = () =>
      screen.getByRole("combobox", { name: "Relay the QR code opens through" })
    await waitFor(() =>
      expect(chooser()).toHaveTextContent("Via SpaceRing · Korea")
    )

    await user.click(chooser())
    let list = await screen.findByRole("listbox")
    await user.click(within(list).getByRole("option", { name: "Office relay" }))
    expect(qrValue()).toBe(shown(OFFICE_LINK))
    expect(chooser()).toHaveTextContent("Via Office relay")

    await user.click(chooser())
    list = await screen.findByRole("listbox")
    await user.click(
      within(list).getByRole("option", { name: "SpaceRing · Korea" })
    )
    expect(qrValue()).toBe(shown(LINK))
  })

  /** Relay access is on whenever some relay is switched on, which is done in
   *  Settings. */
  it("says relay access is off, and points to Settings", async () => {
    relayApi.getRelayStatus.mockResolvedValue(relayStatus({ enabled: false }))
    mount()
    expect(await screen.findByText("Relay access is off")).toBeInTheDocument()
    expect(relayApi.startRelayPairing).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole("button", { name: "Open settings" }))
    expect(api.openSettingsWindow).toHaveBeenCalledWith("remote-access")
  })

  it("says so when relay access is on but no relay is online", async () => {
    relayApi.getRelayStatus.mockResolvedValue(
      relayStatus({ links: [link({ state: "connecting" })] })
    )
    mount()
    expect(
      await screen.findByText("No relay is online right now")
    ).toBeInTheDocument()
    expect(relayApi.startRelayPairing).not.toHaveBeenCalled()
  })

  /** The relay the code opens through dropped: the code is dead (and the
   *  hold let go) until one is back. */
  it("marks the code dead when its relay drops, and takes a new one after", async () => {
    mount()
    await waitFor(() => expect(qrValue()).toBe(shown(LINK)))

    relayApi.getRelayStatus.mockResolvedValue(
      relayStatus({ links: [link({ state: "connecting" })] })
    )
    await act(async () => emit("relay://status-changed"))
    expect(
      await screen.findByText("Relay disconnected, QR code expired")
    ).toBeInTheDocument()
    expect(relayApi.cancelRelayPairing).toHaveBeenCalledTimes(1)
    expect(screen.getByRole("button", { name: "Regenerate" })).toBeDisabled()
    expect(screen.queryByRole("button", { name: "Copy link" })).toBeNull()

    relayApi.startRelayPairing.mockImplementation(async () =>
      pairing({ link: NEXT_LINK, expiresAt: Date.now() + 300_500 })
    )
    relayApi.getRelayStatus.mockResolvedValue(relayStatus())
    await act(async () => emit("relay://status-changed"))
    await waitFor(() => expect(qrValue()).toBe(shown(NEXT_LINK)))
    expect(screen.getByText("Waiting for a scan…")).toBeInTheDocument()
  })

  /** With no relay to pair through, the dialog opens on direct access, and
   *  shows an address other devices can open. */
  it("opens on direct access when only that is on", async () => {
    relayApi.getRelayStatus.mockResolvedValue(relayStatus({ enabled: false }))
    api.getWebServerStatus.mockResolvedValue({
      port: 3080,
      token: "secret",
      addresses: ["http://127.0.0.1:3080", "http://192.168.1.5:3080"],
      bindHost: "0.0.0.0",
    })
    mount()
    await waitFor(() => expect(qrValue()).toBe("http://192.168.1.5:3080"))
    expect(
      screen.getByRole("button", { name: "Copy access token" })
    ).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: "Copy address" })
    ).toBeInTheDocument()
    expect(screen.getAllByText("192.168.1.5:3080").length).toBeGreaterThan(0)
    // One reachable address: nothing to choose, and no step under way.
    expect(screen.queryByRole("combobox")).toBeNull()
    expect(document.querySelector("[aria-current=step]")).toBeNull()
  })

  it("picks among several direct-access addresses", async () => {
    const user = userEvent.setup()
    relayApi.getRelayStatus.mockResolvedValue(relayStatus({ enabled: false }))
    api.getWebServerStatus.mockResolvedValue({
      port: 3080,
      token: "secret",
      addresses: ["http://192.168.1.5:3080", "http://10.0.0.7:3080"],
      bindHost: "0.0.0.0",
    })
    mount()
    await waitFor(() => expect(qrValue()).toBe("http://192.168.1.5:3080"))
    await user.click(screen.getByRole("combobox", { name: "Address" }))
    const list = await screen.findByRole("listbox")
    await user.click(
      within(list).getByRole("option", { name: "10.0.0.7:3080" })
    )
    expect(qrValue()).toBe("http://10.0.0.7:3080")
  })

  /** A browser still trading the shared token for its own asks only after:
   *  asked with the shared token, the answer would carry it. */
  it("reads the server's status only once the device token exchange is done", async () => {
    runtime.desktop = false
    localStorage.setItem("codeg_token", "shared")
    const register: { answer?: (value: unknown) => void } = {}
    const fetchMock = vi.fn(
      () =>
        new Promise((resolve) => {
          register.answer = resolve
        })
    )
    vi.stubGlobal("fetch", fetchMock)
    relayApi.getRelayStatus.mockResolvedValue(relayStatus({ enabled: false }))
    try {
      mount()
      await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1))
      await flush()
      expect(api.getWebServerStatus).not.toHaveBeenCalled()

      register.answer?.({
        ok: true,
        status: 200,
        json: async () => ({ id: 1, token: "cdt_device" }),
      })
      await waitFor(() => expect(api.getWebServerStatus).toHaveBeenCalled())
      expect(localStorage.getItem("codeg_token")).toBe("cdt_device")
    } finally {
      vi.unstubAllGlobals()
      localStorage.clear()
    }
  })

  it("turns direct access on from its tab, after confirming", async () => {
    api.startWebServer.mockResolvedValue({
      port: 3080,
      token: "secret",
      addresses: ["http://192.168.1.5:3080"],
      bindHost: "0.0.0.0",
    })
    mount()
    await waitFor(() => expect(qrValue()).toBe(shown(LINK)))
    fireEvent.mouseDown(screen.getByRole("tab", { name: /Direct access/ }))
    expect(await screen.findByText("Direct access is off")).toBeInTheDocument()

    fireEvent.click(screen.getByRole("button", { name: "Turn on" }))
    const confirm = await screen.findByRole("alertdialog")
    expect(api.startWebServer).not.toHaveBeenCalled()
    fireEvent.click(within(confirm).getByRole("button", { name: "Turn on" }))
    await waitFor(() =>
      expect(api.startWebServer).toHaveBeenCalledWith({
        host: "0.0.0.0",
        port: 3080,
      })
    )
    await waitFor(() => expect(qrValue()).toBe("http://192.168.1.5:3080"))
  })

  describe("a scanned device's request", () => {
    async function ask(request = approval("a")) {
      await act(async () => emit("relay://approval-requested", request))
      return screen.findByText(ASK)
    }

    it("is answered inline: verify, allow, added, add another", async () => {
      mount()
      await waitFor(() => expect(qrValue()).toBe(shown(LINK)))
      await ask()
      expect(screen.queryByText(TITLE)).toBeNull()
      expect(screen.queryByRole("tab")).toBeNull()
      expect(screen.getByTestId("relay-approval-sas")).toHaveTextContent(
        "482 913"
      )
      expect(screen.getByText("Phone a")).toBeInTheDocument()
      expect(screen.getByText("Via SpaceRing")).toBeInTheDocument()
      expect(screen.getByText(/Denied automatically in/)).toBeInTheDocument()
      // Only an answer moves on.
      expect(screen.queryByRole("button", { name: "Close" })).toBeNull()

      fireEvent.click(screen.getByRole("button", { name: "Allow" }))
      await waitFor(() =>
        expect(relayApi.decideRelayApproval).toHaveBeenCalledWith("a", true)
      )
      expect(await screen.findByText("Added Phone a")).toBeInTheDocument()
      // Pairing was held all along.
      expect(relayApi.cancelRelayPairing).not.toHaveBeenCalled()

      fireEvent.click(screen.getByRole("button", { name: "Add another" }))
      expect(await screen.findByText(TITLE)).toBeInTheDocument()
      expect(screen.getByText("Waiting for a scan…")).toBeInTheDocument()
    })

    it("closes from added with Done", async () => {
      const onOpenChange = vi.fn()
      mount(true, onOpenChange)
      await waitFor(() => expect(qrValue()).toBe(shown(LINK)))
      await ask()
      fireEvent.click(screen.getByRole("button", { name: "Allow" }))
      await screen.findByText("Added Phone a")
      fireEvent.click(screen.getByRole("button", { name: "Done" }))
      expect(onOpenChange).toHaveBeenCalledWith(false)
    })

    /** Allowing gives the device the whole computer; removing it later
     *  does not undo what it did. Said where the person decides. */
    it("says what allowing gives the device", async () => {
      mount()
      await waitFor(() => expect(qrValue()).toBe(shown(LINK)))
      await ask()
      expect(screen.getByTestId("relay-approval-scope")).toHaveTextContent(
        enMessages.RemoteAccess.approval.fullControl
      )
    })

    it("cannot be dismissed while asking", async () => {
      const onOpenChange = vi.fn()
      mount(true, onOpenChange)
      await waitFor(() => expect(qrValue()).toBe(shown(LINK)))
      await ask()
      fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" })
      expect(onOpenChange).not.toHaveBeenCalled()
      expect(screen.getByText(ASK)).toBeInTheDocument()
    })

    it("goes back to waiting after Deny", async () => {
      mount()
      await waitFor(() => expect(qrValue()).toBe(shown(LINK)))
      await ask()
      fireEvent.click(screen.getByRole("button", { name: "Deny" }))
      await waitFor(() =>
        expect(relayApi.decideRelayApproval).toHaveBeenCalledWith("a", false)
      )
      expect(await screen.findByText(TITLE)).toBeInTheDocument()
      expect(screen.queryByText(ASK)).toBeNull()
    })

    it("goes back to waiting when resolved elsewhere", async () => {
      mount()
      await waitFor(() => expect(qrValue()).toBe(shown(LINK)))
      await ask()
      await act(async () => emit("relay://approval-resolved", { id: "a" }))
      expect(await screen.findByText(TITLE)).toBeInTheDocument()
      expect(screen.queryByText(ASK)).toBeNull()
    })

    /** No relay has room: the way to the device list instead of Allow; going
     *  there sets the request aside and gets this dialog out of the way. */
    it("points at the device list when there is no room", async () => {
      const onOpenChange = vi.fn()
      mount(true, onOpenChange)
      await waitFor(() => expect(qrValue()).toBe(shown(LINK)))
      await ask(approval("a", { noCapacity: true }))
      expect(screen.queryByRole("button", { name: "Allow" })).toBeNull()
      expect(
        screen.getByText(/The relays have no room for another device/)
      ).toBeInTheDocument()
      fireEvent.click(screen.getByRole("button", { name: "Manage devices" }))
      expect(api.openSettingsWindow).toHaveBeenCalledWith("remote-access")
      expect(onOpenChange).toHaveBeenCalledWith(false)
      expect(localStorage.getItem("codeg:relay-approvals-set-aside")).toBe(
        JSON.stringify(["a"])
      )
    })

    /** On the relay tab this dialog answers; the global dialog of this
     *  window stays away, and comes back once this one is closed. */
    it("keeps the global approval dialog away while it answers", async () => {
      const view = render(
        <NextIntlClientProvider locale="en" messages={enMessages}>
          <RemoteAccessApprovalHost />
          <ConnectDeviceDialog open onOpenChange={() => {}} />
        </NextIntlClientProvider>
      )
      await waitFor(() => expect(qrValue()).toBe(shown(LINK)))
      await ask()
      await flush()
      expect(screen.getAllByText(ASK)).toHaveLength(1)
      expect(screen.getAllByRole("dialog")).toHaveLength(1)

      view.rerender(
        <NextIntlClientProvider locale="en" messages={enMessages}>
          <RemoteAccessApprovalHost />
          <ConnectDeviceDialog open={false} onOpenChange={() => {}} />
        </NextIntlClientProvider>
      )
      expect(await screen.findByText(ASK)).toBeInTheDocument()
      expect(screen.getByText("Phone a")).toBeInTheDocument()
    })

    it("leaves requests to the global dialog on the direct tab", async () => {
      render(
        <NextIntlClientProvider locale="en" messages={enMessages}>
          <RemoteAccessApprovalHost />
          <ConnectDeviceDialog
            open
            defaultTab="direct"
            onOpenChange={() => {}}
          />
        </NextIntlClientProvider>
      )
      await screen.findByText("Direct access is off")
      await ask()
      // The question is the global one: the dialog behind keeps its title.
      expect(screen.getByText(TITLE)).toBeInTheDocument()
    })
  })
})
