import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { WebServerInfo } from "@/lib/api"
import type {
  RelayLinkStatus,
  RelayPairing,
  RelayStatus,
} from "@/lib/remote-access/types"

const relayApi = vi.hoisted(() => ({
  getRelayStatus: vi.fn<() => Promise<RelayStatus>>(),
  startRelayPairing: vi.fn<() => Promise<RelayPairing>>(),
  cancelRelayPairing: vi.fn<() => Promise<void>>(),
  setRelayEnabled: vi.fn<(enabled: boolean) => Promise<RelayStatus>>(),
  listRelayDevices: vi.fn(async () => []),
  listRelayApprovals: vi.fn(async () => []),
  getDirectAccessClients: vi.fn(async () => ({ online: 0 })),
}))
vi.mock("@/lib/remote-access/api", () => relayApi)

const api = vi.hoisted(() => ({
  getWebServerStatus: vi.fn<() => Promise<WebServerInfo | null>>(),
  openSettingsWindow: vi.fn(async () => {}),
}))
vi.mock("@/lib/api", () => ({
  ...api,
  WEB_SERVICE_STATUS_CHANGED_EVENT: "web-service://status-changed",
}))

const handlers = new Map<string, (payload: unknown) => void>()
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn((event: string, handler: (payload: unknown) => void) => {
    handlers.set(event, handler)
    return Promise.resolve(() => {})
  }),
  onTransportReconnect: () => null,
}))
const runtime = vi.hoisted(() => ({ desktop: true }))
vi.mock("@/lib/transport", () => ({
  isDesktop: () => runtime.desktop,
  isRemoteDesktopMode: () => false,
}))
vi.mock("@/lib/relay/embedded", () => ({ isRelayEmbedded: () => false }))
// The code itself is the library's business; what it encodes is ours.
vi.mock("qrcode.react", () => ({
  QRCodeSVG: ({ value }: { value: string }) => (
    <div data-testid="qr" data-value={value} />
  ),
}))

import { ConnectDeviceDialog } from "./connect-device-dialog"
import enMessages from "@/i18n/messages/en.json"

const LINK = "https://relay.spacering.net/#pair=one"
const NEXT_LINK = "https://relay.spacering.net/#pair=two"
const OFFICE_LINK = "https://relay.office.example/#pair=one"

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
    enabled: true,
    hostId: "h1",
    srn: { signedIn: true, needsScope: false, displayName: "me" },
    links: [link()],
    maxOwnRelays: 5,
    onlineDevices: 0,
    pairing: null,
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

function mount(open = true) {
  const view = render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ConnectDeviceDialog open={open} onOpenChange={() => {}} />
    </NextIntlClientProvider>
  )
  return {
    ...view,
    setOpen(next: boolean) {
      view.rerender(
        <NextIntlClientProvider locale="en" messages={enMessages}>
          <ConnectDeviceDialog open={next} onOpenChange={() => {}} />
        </NextIntlClientProvider>
      )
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

beforeEach(() => {
  vi.clearAllMocks()
  handlers.clear()
  runtime.desktop = true
  relayApi.getRelayStatus.mockResolvedValue(relayStatus())
  relayApi.startRelayPairing.mockImplementation(async () => pairing())
  relayApi.cancelRelayPairing.mockResolvedValue(undefined)
  relayApi.setRelayEnabled.mockResolvedValue(relayStatus())
  api.getWebServerStatus.mockResolvedValue(null)
})

afterEach(() => {
  vi.useRealTimers()
})

describe("ConnectDeviceDialog", () => {
  it("arms a pairing when opened and shows its link", async () => {
    mount()
    await waitFor(() => expect(qrValue()).toBe(LINK))
    expect(relayApi.startRelayPairing).toHaveBeenCalledTimes(1)
    expect(
      screen.getByText("Expires in 5:00 · pairs one device")
    ).toBeInTheDocument()
  })

  it("withdraws the pairing when closed", async () => {
    const view = mount()
    await waitFor(() => expect(qrValue()).toBe(LINK))
    view.setOpen(false)
    await waitFor(() =>
      expect(relayApi.cancelRelayPairing).toHaveBeenCalledTimes(1)
    )
  })

  it("withdraws its pairing when the backend still holds it", async () => {
    const ours = pairing()
    relayApi.startRelayPairing.mockResolvedValue(ours)
    const view = mount()
    await waitFor(() => expect(qrValue()).toBe(LINK))
    relayApi.getRelayStatus.mockResolvedValue(relayStatus({ pairing: ours }))
    view.setOpen(false)
    await waitFor(() =>
      expect(relayApi.cancelRelayPairing).toHaveBeenCalledTimes(1)
    )
  })

  /** One pairing is armed for the whole computer: a dialog in another
   *  window that armed its own since keeps it when this one closes. */
  it("leaves a pairing another window armed since", async () => {
    const view = mount()
    await waitFor(() => expect(qrValue()).toBe(LINK))
    const calls = relayApi.getRelayStatus.mock.calls.length
    relayApi.getRelayStatus.mockResolvedValue(
      relayStatus({ pairing: pairing({ link: NEXT_LINK }) })
    )
    view.setOpen(false)
    await waitFor(() =>
      expect(relayApi.getRelayStatus.mock.calls.length).toBeGreaterThan(calls)
    )
    await flush()
    expect(relayApi.cancelRelayPairing).not.toHaveBeenCalled()
  })

  it("arms a new code once its pairing is withdrawn elsewhere", async () => {
    const ours = pairing()
    relayApi.startRelayPairing
      .mockResolvedValueOnce(ours)
      .mockResolvedValue(pairing({ link: NEXT_LINK }))
    mount()
    await waitFor(() => expect(qrValue()).toBe(LINK))

    relayApi.getRelayStatus.mockResolvedValue(relayStatus({ pairing: ours }))
    await act(async () => {
      handlers.get("relay://status-changed")?.(null)
    })
    await flush()
    expect(qrValue()).toBe(LINK)
    expect(relayApi.startRelayPairing).toHaveBeenCalledTimes(1)

    // Another window's dialog closed and withdrew it.
    relayApi.getRelayStatus.mockResolvedValue(relayStatus())
    await act(async () => {
      handlers.get("relay://status-changed")?.(null)
    })
    await waitFor(() => expect(qrValue()).toBe(NEXT_LINK))
    expect(relayApi.startRelayPairing).toHaveBeenCalledTimes(2)
  })

  it("withdraws a pairing armed after it closed", async () => {
    const late = pairing()
    let resolveStart!: (p: RelayPairing) => void
    relayApi.startRelayPairing.mockImplementation(
      () => new Promise((resolve) => (resolveStart = resolve))
    )
    const view = mount()
    await waitFor(() => expect(relayApi.startRelayPairing).toHaveBeenCalled())
    // The backend armed it already: the status read on close sees it, but
    // the dialog has not been told it is its own yet.
    relayApi.getRelayStatus.mockResolvedValue(relayStatus({ pairing: late }))
    view.setOpen(false)
    await flush()
    expect(relayApi.cancelRelayPairing).not.toHaveBeenCalled()

    await act(async () => resolveStart(late))
    await waitFor(() =>
      expect(relayApi.cancelRelayPairing).toHaveBeenCalledTimes(1)
    )
  })

  it("counts down, then offers a new code once expired", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    mount()
    await waitFor(() => expect(qrValue()).toBe(LINK))

    await act(async () => {
      vi.advanceTimersByTime(65_000)
    })
    expect(screen.getByText(/Expires in 3:5\d/)).toBeInTheDocument()

    await act(async () => {
      vi.advanceTimersByTime(240_000)
    })
    expect(screen.getAllByText("QR code expired").length).toBeGreaterThan(0)

    relayApi.startRelayPairing.mockImplementation(async () =>
      pairing({ link: NEXT_LINK })
    )
    fireEvent.click(screen.getByRole("button", { name: "Regenerate" }))
    await waitFor(() => expect(qrValue()).toBe(NEXT_LINK))
    expect(relayApi.startRelayPairing).toHaveBeenCalledTimes(2)
    expect(screen.queryByText("QR code expired")).toBeNull()
  })

  /** After a scan (or on expiry) the backend arms a fresh secret itself and
   *  announces it: the code follows without asking again. */
  it("takes a secret the backend armed after its own", async () => {
    mount()
    await waitFor(() => expect(qrValue()).toBe(LINK))

    relayApi.getRelayStatus.mockResolvedValue(
      relayStatus({
        pairing: pairing({
          link: NEXT_LINK,
          expiresAt: Date.now() + 301_000,
        }),
      })
    )
    await act(async () => {
      handlers.get("relay://status-changed")?.(null)
    })
    await waitFor(() => expect(qrValue()).toBe(NEXT_LINK))
    expect(relayApi.startRelayPairing).toHaveBeenCalledTimes(1)
  })

  it("opens the same secret through another relay", async () => {
    relayApi.startRelayPairing.mockImplementation(async () =>
      pairing({
        alternatives: [
          { relayId: "own-1", relayName: "Office relay", url: OFFICE_LINK },
        ],
      })
    )
    mount()
    await waitFor(() => expect(qrValue()).toBe(LINK))
    fireEvent.click(screen.getByRole("button", { name: "Office relay" }))
    expect(qrValue()).toBe(OFFICE_LINK)
    fireEvent.click(screen.getByRole("button", { name: "relay.spacering.net" }))
    expect(qrValue()).toBe(LINK)
  })

  it("says why relay pairing is off, and turns it on", async () => {
    relayApi.getRelayStatus.mockResolvedValue(relayStatus({ enabled: false }))
    mount()
    const enable = await screen.findByRole("button", {
      name: "Turn on Relay access",
    })
    expect(relayApi.startRelayPairing).not.toHaveBeenCalled()
    fireEvent.click(enable)
    await waitFor(() =>
      expect(relayApi.setRelayEnabled).toHaveBeenCalledWith(true)
    )
  })

  it("says so when relay access is on but no relay is online", async () => {
    relayApi.getRelayStatus.mockResolvedValue(
      relayStatus({ links: [link({ state: "connecting" })] })
    )
    mount()
    expect(
      await screen.findByText(
        "Relay access is on, but no relay is online right now."
      )
    ).toBeInTheDocument()
    expect(relayApi.startRelayPairing).not.toHaveBeenCalled()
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
  })

  it("explains a direct-access tab that is off", async () => {
    mount()
    await waitFor(() => expect(qrValue()).toBe(LINK))
    fireEvent.mouseDown(screen.getByRole("tab", { name: /Direct access/ }))
    expect(
      await screen.findByText("Turn on Direct access first.")
    ).toBeInTheDocument()
  })
})
