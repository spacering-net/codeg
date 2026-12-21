import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type {
  DirectApprovalRequest,
  RelayApprovalRequest,
} from "@/lib/remote-access/types"

type Decide = (
  id: string,
  allow: boolean,
  options?: { authToken?: string }
) => Promise<void>

const relayApi = vi.hoisted(() => ({
  listRelayApprovals: vi.fn<() => Promise<RelayApprovalRequest[]>>(),
  decideRelayApproval: vi.fn<Decide>(),
  getRelayStatus: vi.fn(),
  listRelayDevices: vi.fn(async () => []),
  getDirectAccessClients: vi.fn(async () => ({ online: 0 })),
  listDirectApprovals: vi.fn<() => Promise<DirectApprovalRequest[]>>(),
  decideDirectApproval: vi.fn<Decide>(),
}))
vi.mock("@/lib/remote-access/api", () => relayApi)

const api = vi.hoisted(() => ({ openSettingsWindow: vi.fn(async () => {}) }))
vi.mock("@/lib/api", () => api)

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
  pathname: "/workspace",
}))
vi.mock("@/lib/transport", () => ({
  isDesktop: () => runtime.desktop,
  isRemoteDesktopMode: () => runtime.remote,
}))
vi.mock("@/lib/relay/embedded", () => ({
  isRelayEmbedded: () => runtime.embedded,
  isReachedThroughRelay: () => runtime.embedded,
}))
vi.mock("next/navigation", () => ({ usePathname: () => runtime.pathname }))

import { RemoteAccessApprovalHost, showsApprovals } from "./approval-host"
import {
  resetAnsweredApprovals,
  useInlineApprovalSurface,
} from "./approval-queue"
import enMessages from "@/i18n/messages/en.json"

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
    source: "pair",
    sas: "482913",
    expiresAt: Date.now() + 300_000,
    noCapacity: false,
    ...overrides,
  }
}

function mount() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <RemoteAccessApprovalHost />
    </NextIntlClientProvider>
  )
}

function directApproval(
  id: string,
  overrides: Partial<DirectApprovalRequest> = {}
): DirectApprovalRequest {
  return {
    id,
    deviceName: `Codeg iOS ${id}`,
    userAgent: "CodegMobile/1.0",
    clientIp: "192.168.1.20",
    expiresAt: Date.now() + 300_000,
    ...overrides,
  }
}

/** Stands for the "Add device" dialog answering requests itself. */
function InlineSurface({
  active,
  kind = "relay",
}: {
  active: boolean
  kind?: "relay" | "direct"
}) {
  useInlineApprovalSurface(kind, active)
  return null
}

beforeEach(() => {
  vi.clearAllMocks()
  handlers.clear()
  runtime.desktop = true
  runtime.remote = false
  runtime.embedded = false
  runtime.pathname = "/workspace"
  localStorage.clear()
  resetAnsweredApprovals()
  relayApi.listRelayApprovals.mockResolvedValue([])
  relayApi.decideRelayApproval.mockResolvedValue(undefined)
  relayApi.listDirectApprovals.mockResolvedValue([])
  relayApi.decideDirectApproval.mockResolvedValue(undefined)
})

afterEach(() => {
  window.history.replaceState(null, "", "/")
})

describe("showsApprovals", () => {
  it("covers the workspace, phone UI and settings windows only", () => {
    expect(showsApprovals("/workspace")).toBe(true)
    expect(showsApprovals("/mobile")).toBe(true)
    expect(showsApprovals("/mobile/")).toBe(true)
    expect(showsApprovals("/mobilex")).toBe(false)
    expect(showsApprovals("/workspace/")).toBe(true)
    expect(showsApprovals("/settings/remote-access")).toBe(true)
    expect(showsApprovals("/login")).toBe(false)
    expect(showsApprovals("/pet")).toBe(false)
    expect(showsApprovals("/")).toBe(false)
  })
})

describe("RemoteAccessApprovalHost", () => {
  it("shows the verification code of a waiting request", async () => {
    relayApi.listRelayApprovals.mockResolvedValue([approval("a")])
    mount()
    expect(await screen.findByText("Add this device?")).toBeInTheDocument()
    expect(screen.getByTestId("relay-approval-sas")).toHaveTextContent(
      "482 913"
    )
    expect(screen.getByText("Phone a")).toBeInTheDocument()
    expect(screen.getByText("Via SpaceRing")).toBeInTheDocument()
    expect(screen.getByText(/Denied automatically in/)).toBeInTheDocument()
  })

  /** A device of this computer's SpaceRing account: SpaceRing vouched for
   *  it, so there is no code to compare; the answer goes to the relay. */
  it("asks about a device of the SpaceRing account without a code", async () => {
    relayApi.listRelayApprovals.mockResolvedValue([
      approval("p", { source: "account", sas: undefined }),
    ])
    mount()
    expect(
      await screen.findByTestId("relay-approval-account")
    ).toHaveTextContent(
      "Phone p on your SpaceRing account wants to connect to this computer"
    )
    expect(screen.queryByTestId("relay-approval-sas")).toBeNull()
    expect(screen.getByText("Via SpaceRing")).toBeInTheDocument()
    expect(screen.getByTestId("relay-approval-scope")).toBeInTheDocument()

    fireEvent.click(screen.getByRole("button", { name: "Allow" }))
    await waitFor(() =>
      expect(relayApi.decideRelayApproval).toHaveBeenCalledWith("p", true)
    )
  })

  /** The "Add device" dialog answers inline while open on its relay tab:
   *  this window's global dialog stays away meanwhile. */
  it("stays away while an inline surface answers, and comes back after", async () => {
    relayApi.listRelayApprovals.mockResolvedValue([approval("a")])
    const tree = (active: boolean) => (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <InlineSurface active={active} />
        <RemoteAccessApprovalHost />
      </NextIntlClientProvider>
    )
    const view = render(tree(true))
    await waitFor(() => expect(relayApi.listRelayApprovals).toHaveBeenCalled())
    await act(async () => {})
    expect(screen.queryByText("Phone a")).toBeNull()

    view.rerender(tree(false))
    expect(await screen.findByText("Phone a")).toBeInTheDocument()
  })

  /** A device that scanned the direct-access code: no code to compare, its
   *  name and address instead; the answer goes to direct access. */
  it("asks about a device that scanned the direct-access code", async () => {
    relayApi.listDirectApprovals.mockResolvedValue([directApproval("d")])
    mount()
    expect(await screen.findByTestId("direct-approval-ask")).toHaveTextContent(
      "Codeg iOS d wants to connect via direct access"
    )
    expect(screen.getByText("192.168.1.20")).toBeInTheDocument()
    expect(screen.queryByTestId("relay-approval-sas")).toBeNull()
    expect(screen.getByTestId("relay-approval-scope")).toBeInTheDocument()

    fireEvent.click(screen.getByRole("button", { name: "Allow" }))
    await waitFor(() =>
      expect(relayApi.decideDirectApproval).toHaveBeenCalledWith("d", true)
    )
    expect(relayApi.decideRelayApproval).not.toHaveBeenCalled()
    await waitFor(() =>
      expect(screen.queryByText("Add this device?")).toBeNull()
    )
  })

  it("asks about a known phone adding its other way in", async () => {
    relayApi.listDirectApprovals.mockResolvedValue([
      directApproval("a", { adds: "relay" }),
    ])
    const view = mount()
    expect(await screen.findByTestId("direct-approval-ask")).toHaveTextContent(
      "Codeg iOS a wants to add relay access"
    )
    expect(screen.getByText("Already one of your devices")).toBeInTheDocument()

    fireEvent.click(screen.getByRole("button", { name: "Allow" }))
    await waitFor(() =>
      expect(relayApi.decideDirectApproval).toHaveBeenCalledWith("a", true)
    )
    view.unmount()

    relayApi.listDirectApprovals.mockResolvedValue([
      directApproval("b", { adds: "lan" }),
    ])
    mount()
    expect(await screen.findByTestId("direct-approval-ask")).toHaveTextContent(
      "Codeg iOS b wants to add LAN access"
    )
  })

  it("follows direct-access requests as they come and go", async () => {
    mount()
    await waitFor(() => expect(relayApi.listDirectApprovals).toHaveBeenCalled())
    await act(async () =>
      handlers.get("direct-pairing://approval-requested")?.(directApproval("d"))
    )
    expect(await screen.findByText("Codeg iOS d")).toBeInTheDocument()
    await act(async () =>
      handlers.get("direct-pairing://approval-resolved")?.({ id: "d" })
    )
    await waitFor(() => expect(screen.queryByText("Codeg iOS d")).toBeNull())
  })

  it("says so when there is no room for another direct-access device", async () => {
    relayApi.listDirectApprovals.mockResolvedValue([directApproval("d")])
    relayApi.decideDirectApproval.mockRejectedValue({
      code: "already_exists",
      message: "full",
      detail: "direct_devices_full",
    })
    mount()
    await screen.findByText("Codeg iOS d")
    fireEvent.click(screen.getByRole("button", { name: "Allow" }))
    expect(
      await screen.findByText(/no room for another direct-access device/)
    ).toBeInTheDocument()
  })

  /** An inline surface for one kind leaves the other kind to this dialog. */
  it("leaves only the inline surface's kind to it", async () => {
    relayApi.listRelayApprovals.mockResolvedValue([approval("a")])
    relayApi.listDirectApprovals.mockResolvedValue([directApproval("d")])
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <InlineSurface active kind="direct" />
        <RemoteAccessApprovalHost />
      </NextIntlClientProvider>
    )
    expect(await screen.findByText("Phone a")).toBeInTheDocument()
    expect(screen.queryByText(/more request/)).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "Deny" }))
    await waitFor(() =>
      expect(relayApi.decideRelayApproval).toHaveBeenCalledWith("a", false)
    )
    await waitFor(() => expect(screen.queryByText("Phone a")).toBeNull())
    expect(screen.queryByText("Codeg iOS d")).toBeNull()
  })

  it("answers the oldest request first, then shows the next", async () => {
    relayApi.listRelayApprovals.mockResolvedValue([
      approval("a"),
      approval("b", { sas: "111222" }),
    ])
    mount()
    await screen.findByText("Phone a")
    expect(screen.getByText(/1 more request/)).toBeInTheDocument()

    fireEvent.click(screen.getByRole("button", { name: "Allow" }))
    await waitFor(() =>
      expect(relayApi.decideRelayApproval).toHaveBeenCalledWith("a", true)
    )
    expect(await screen.findByText("Phone b")).toBeInTheDocument()

    fireEvent.click(screen.getByRole("button", { name: "Deny" }))
    await waitFor(() =>
      expect(relayApi.decideRelayApproval).toHaveBeenCalledWith("b", false)
    )
    await waitFor(() =>
      expect(screen.queryByText("Add this device?")).toBeNull()
    )
  })

  it("keeps the request up when the answer does not go through", async () => {
    relayApi.listRelayApprovals.mockResolvedValue([approval("a")])
    relayApi.decideRelayApproval.mockRejectedValue(new Error("offline"))
    mount()
    await screen.findByText("Phone a")
    fireEvent.click(screen.getByRole("button", { name: "Allow" }))
    // In the page's words, not the backend's.
    const alert = await screen.findByRole("alert")
    expect(alert).toHaveTextContent(
      enMessages.RemoteAccess.approval.answerFailed
    )
    expect(alert).not.toHaveTextContent("offline")
    expect(screen.getByText("Phone a")).toBeInTheDocument()
  })

  it("says a known refusal in the page's words", async () => {
    relayApi.listRelayApprovals.mockResolvedValue([approval("a")])
    relayApi.decideRelayApproval.mockRejectedValue({
      code: "io_error",
      message: "Relay access is not running",
      detail: "relay_unavailable",
    })
    mount()
    await screen.findByText("Phone a")
    fireEvent.click(screen.getByRole("button", { name: "Allow" }))
    expect(await screen.findByRole("alert")).toHaveTextContent(
      enMessages.RemoteAccessSettings.relay.commandError.relay_unavailable
    )
  })

  /** A browser signed in as a device answers with the access token. */
  it("confirms the answer with the access token when asked for it", async () => {
    relayApi.listRelayApprovals.mockResolvedValue([approval("a")])
    relayApi.decideRelayApproval.mockRejectedValueOnce({
      code: "permission_denied",
      message: "This takes the shared access token",
      detail: "shared_token_required",
    })
    mount()
    await screen.findByText("Phone a")
    fireEvent.click(screen.getByRole("button", { name: "Allow" }))
    const token = await screen.findByLabelText(
      enMessages.RemoteAccess.sharedToken.label
    )
    fireEvent.change(token, { target: { value: "shared-secret" } })
    fireEvent.click(
      screen.getByRole("button", {
        name: enMessages.RemoteAccess.sharedToken.confirm,
      })
    )
    await waitFor(() => expect(screen.queryByText("Phone a")).toBeNull())
    expect(relayApi.decideRelayApproval).toHaveBeenLastCalledWith("a", true, {
      authToken: "shared-secret",
    })
  })

  it("says what allowing gives the device", async () => {
    relayApi.listRelayApprovals.mockResolvedValue([approval("a")])
    mount()
    await screen.findByText("Phone a")
    expect(screen.getByTestId("relay-approval-scope")).toHaveTextContent(
      enMessages.RemoteAccess.approval.fullControl
    )
  })

  /** Answered in another window (or expired) a moment before: the backend
   *  no longer has it, and there is nothing to say about that. */
  it("goes quietly when the request was already answered elsewhere", async () => {
    relayApi.listRelayApprovals.mockResolvedValue([approval("a")])
    relayApi.decideRelayApproval.mockRejectedValue({
      code: "not_found",
      message: "No such approval request",
    })
    mount()
    await screen.findByText("Phone a")
    fireEvent.click(screen.getByRole("button", { name: "Allow" }))
    await waitFor(() => expect(screen.queryByText("Phone a")).toBeNull())
    expect(screen.queryByRole("alert")).toBeNull()
  })

  it("closes when the request is resolved elsewhere", async () => {
    mount()
    await waitFor(() => expect(relayApi.listRelayApprovals).toHaveBeenCalled())
    act(() => {
      handlers.get("relay://approval-requested")?.(approval("a"))
    })
    expect(await screen.findByText("Phone a")).toBeInTheDocument()
    act(() => {
      handlers.get("relay://approval-resolved")?.({ id: "a" })
    })
    await waitFor(() => expect(screen.queryByText("Phone a")).toBeNull())
  })

  /** No relay has room: allowing is impossible, so there is no Allow, only
   *  the way to the device list. */
  it("offers the device list instead of Allow when there is no room", async () => {
    relayApi.listRelayApprovals.mockResolvedValue([
      approval("a", { noCapacity: true }),
    ])
    mount()
    await screen.findByText("Phone a")
    expect(screen.queryByRole("button", { name: "Allow" })).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "Manage devices" }))
    expect(api.openSettingsWindow).toHaveBeenCalledWith("remote-access")
  })

  /** The dialog cannot be dismissed, so it would block the very device
   *  list it points at: going there sets the request aside until a relay
   *  has room. */
  it("sets a request aside while devices are managed, then brings it back", async () => {
    relayApi.listRelayApprovals.mockResolvedValue([
      approval("a", { noCapacity: true }),
    ])
    mount()
    await screen.findByText("Phone a")
    fireEvent.click(screen.getByRole("button", { name: "Manage devices" }))
    await waitFor(() => expect(screen.queryByText("Phone a")).toBeNull())

    // Still full after a change elsewhere: stays aside.
    await act(async () => {
      handlers.get("relay://status-changed")?.(null)
    })
    expect(screen.queryByText("Phone a")).toBeNull()

    // A device was removed: the backend now has room for this one.
    relayApi.listRelayApprovals.mockResolvedValue([approval("a")])
    await act(async () => {
      handlers.get("relay://devices-changed")?.(null)
    })
    expect(await screen.findByText("Phone a")).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Allow" })).toBeInTheDocument()
  })

  /** "Manage devices" opens the Settings window, whose own host must not
   *  put the request back in front of the device list. */
  it("keeps a request set aside in every window", async () => {
    relayApi.listRelayApprovals.mockResolvedValue([
      approval("a", { noCapacity: true }),
    ])
    mount()
    await screen.findByText("Phone a")
    fireEvent.click(screen.getByRole("button", { name: "Manage devices" }))
    await waitFor(() => expect(screen.queryByText("Phone a")).toBeNull())

    // The Settings window's host, mounted afterwards.
    runtime.pathname = "/settings/remote-access"
    mount()
    await waitFor(() =>
      expect(relayApi.listRelayApprovals).toHaveBeenCalledTimes(2)
    )
    await act(async () => {})
    expect(screen.queryByText("Phone a")).toBeNull()
  })

  it("follows a request set aside in another window", async () => {
    relayApi.listRelayApprovals.mockResolvedValue([
      approval("a", { noCapacity: true }),
    ])
    mount()
    await screen.findByText("Phone a")

    act(() => {
      localStorage.setItem(
        "codeg:relay-approvals-set-aside",
        JSON.stringify(["a"])
      )
      window.dispatchEvent(
        new StorageEvent("storage", { key: "codeg:relay-approvals-set-aside" })
      )
    })
    await waitFor(() => expect(screen.queryByText("Phone a")).toBeNull())
  })

  it("forgets a set-aside request once it is gone, and survives garbage", async () => {
    localStorage.setItem("codeg:relay-approvals-set-aside", "{not json")
    relayApi.listRelayApprovals.mockResolvedValue([
      approval("a", { noCapacity: true }),
    ])
    mount()
    await screen.findByText("Phone a")
    fireEvent.click(screen.getByRole("button", { name: "Manage devices" }))
    await waitFor(() => expect(screen.queryByText("Phone a")).toBeNull())
    expect(localStorage.getItem("codeg:relay-approvals-set-aside")).toBe(
      JSON.stringify(["a"])
    )

    act(() => {
      handlers.get("relay://approval-resolved")?.({ id: "a" })
    })
    await waitFor(() =>
      expect(localStorage.getItem("codeg:relay-approvals-set-aside")).toBeNull()
    )
  })

  it("stays out of other routes", async () => {
    runtime.pathname = "/pet"
    relayApi.listRelayApprovals.mockResolvedValue([approval("a")])
    mount()
    await act(async () => {})
    expect(relayApi.listRelayApprovals).not.toHaveBeenCalled()
    expect(screen.queryByText("Phone a")).toBeNull()
  })

  /** A remote-desktop window mounts this before `RemoteConnectionGate` has
   *  set its remote transport up: the URL already says it is remote, so
   *  this computer's requests stay in this computer's windows (an answer
   *  here would go to the remote server). */
  it("stays out of a remote-desktop window mounted before its transport", async () => {
    window.history.replaceState(null, "", "/workspace?remoteConnectionId=7")
    relayApi.listRelayApprovals.mockResolvedValue([approval("a")])
    mount()
    // The gate sets the remote transport up afterwards.
    runtime.remote = true
    await act(async () => {})
    act(() => {
      handlers.get("relay://approval-requested")?.(approval("b"))
    })
    expect(relayApi.listRelayApprovals).not.toHaveBeenCalled()
    expect(screen.queryByText("Add this device?")).toBeNull()
  })

  it("stays out of the relay Shell", async () => {
    runtime.desktop = false
    runtime.embedded = true
    mount()
    await act(async () => {})
    expect(relayApi.listRelayApprovals).not.toHaveBeenCalled()
  })
})
