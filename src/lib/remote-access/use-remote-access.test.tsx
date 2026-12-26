import { act, renderHook, waitFor } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type {
  DirectDevice,
  RelayApprovalRequest,
  RelayDevice,
  RelayStatus,
} from "@/lib/remote-access/types"
import { srnRegionStatus } from "@/lib/remote-access/testing"

const api = vi.hoisted(() => ({
  getRelayStatus: vi.fn<() => Promise<RelayStatus>>(),
  listRelayDevices: vi.fn<() => Promise<RelayDevice[]>>(),
  listRelayApprovals: vi.fn<() => Promise<RelayApprovalRequest[]>>(),
  getDirectAccessClients: vi.fn<() => Promise<{ online: number }>>(),
  listDirectDevices: vi.fn<() => Promise<DirectDevice[]>>(),
}))
vi.mock("@/lib/remote-access/api", () => api)

const handlers = new Map<string, (payload: unknown) => void>()
const platform = vi.hoisted(() => ({
  subscribe: vi.fn((event: string, handler: (payload: unknown) => void) => {
    handlers.set(event, handler)
    return Promise.resolve(() => {
      handlers.delete(event)
    })
  }),
  onTransportReconnect: vi.fn(() => null),
}))
vi.mock("@/lib/platform", () => platform)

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

import {
  hasRemoteAccessUi,
  isRemoteConnectionWindow,
  toLocalDeadline,
  useDirectAccessClients,
  useDirectDevices,
  useRelayApprovals,
  useRelayStatus,
} from "./use-remote-access"
import {
  DIRECT_ACCESS_CLIENTS_CHANGED_EVENT,
  RELAY_APPROVAL_REQUESTED_EVENT,
  RELAY_APPROVAL_RESOLVED_EVENT,
  RELAY_DEVICES_CHANGED_EVENT,
  RELAY_STATUS_CHANGED_EVENT,
} from "./types"

function relayStatus(overrides: Partial<RelayStatus> = {}): RelayStatus {
  return {
    enabled: true,
    hostId: "h1",
    srn: { signedIn: true, needsScope: false, displayName: "me" },
    links: [],
    maxOwnRelays: 5,
    useProxy: true,
    clockSkewSecs: null,
    onlineDevices: 0,
    pairing: null,
    srnRegion: srnRegionStatus(),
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
    source: "pair",
    sas: "482913",
    expiresAt: Date.now() + 60_000,
    noCapacity: false,
    ...overrides,
  }
}

function emit(event: string, payload: unknown) {
  act(() => {
    handlers.get(event)?.(payload)
  })
}

beforeEach(() => {
  vi.clearAllMocks()
  handlers.clear()
  runtime.desktop = true
  runtime.remote = false
  runtime.embedded = false
  api.getRelayStatus.mockResolvedValue(relayStatus())
  api.listRelayDevices.mockResolvedValue([])
  api.listRelayApprovals.mockResolvedValue([])
  api.getDirectAccessClients.mockResolvedValue({ online: 0 })
  api.listDirectDevices.mockResolvedValue([])
})

afterEach(() => {
  vi.useRealTimers()
  window.history.replaceState(null, "", "/")
})

describe("hasRemoteAccessUi", () => {
  it("is on for the desktop's own windows", () => {
    expect(hasRemoteAccessUi()).toBe(true)
  })

  it("is off in a remote-desktop window", () => {
    runtime.remote = true
    expect(hasRemoteAccessUi()).toBe(false)
  })

  it("is on for a browser on codeg-server's direct access", () => {
    runtime.desktop = false
    expect(hasRemoteAccessUi()).toBe(true)
  })

  it("is off inside the relay Shell", () => {
    runtime.desktop = false
    runtime.embedded = true
    expect(hasRemoteAccessUi()).toBe(false)
  })

  /** A remote-desktop window's transport is only set once its connection is
   *  read; the URL says so from the first render. */
  it("is off in a remote-desktop window before its transport is set", () => {
    window.history.replaceState(null, "", "/workspace?remoteConnectionId=3")
    expect(isRemoteConnectionWindow()).toBe(true)
    expect(hasRemoteAccessUi()).toBe(false)
  })

  it("reads no remote connection from a plain URL", () => {
    window.history.replaceState(null, "", "/workspace?folderId=1")
    expect(isRemoteConnectionWindow()).toBe(false)
    expect(hasRemoteAccessUi()).toBe(true)
  })

  it("asks nothing from a remote-desktop window mounted before its transport", async () => {
    window.history.replaceState(null, "", "/workspace?remoteConnectionId=3")
    const { result } = renderHook(() => useRelayApprovals())
    // The gate sets the remote transport up afterwards.
    runtime.remote = true
    await act(async () => {})
    expect(api.listRelayApprovals).not.toHaveBeenCalled()
    expect(platform.subscribe).not.toHaveBeenCalled()
    expect(result.current).toEqual([])
  })
})

describe("toLocalDeadline", () => {
  it("keeps a deadline within the term", () => {
    expect(toLocalDeadline(1_000 + 60_000, 1_000)).toBe(61_000)
  })

  it("reads a past or far-off deadline as clock skew: a full term", () => {
    expect(toLocalDeadline(500, 1_000)).toBe(1_000 + 300_000)
    expect(toLocalDeadline(1_000 + 3_600_000, 1_000)).toBe(1_000 + 300_000)
  })
})

describe("useRelayStatus", () => {
  it("subscribes before the first read", async () => {
    const { result } = renderHook(() => useRelayStatus())
    await waitFor(() => expect(result.current.status).toBeTruthy())
    expect(platform.subscribe.mock.invocationCallOrder[0]).toBeLessThan(
      api.getRelayStatus.mock.invocationCallOrder[0]
    )
  })

  it("re-reads on every status broadcast", async () => {
    const { result } = renderHook(() => useRelayStatus())
    await waitFor(() => expect(result.current.status?.enabled).toBe(true))

    api.getRelayStatus.mockResolvedValue(relayStatus({ enabled: false }))
    emit(RELAY_STATUS_CHANGED_EVENT, null)
    await waitFor(() => expect(result.current.status?.enabled).toBe(false))
  })

  /** A read issued before a broadcast is older than it, and must not
   *  overwrite what the broadcast's own re-read found. */
  it("drops an answer overtaken by a broadcast", async () => {
    let resolveFirst!: (status: RelayStatus) => void
    api.getRelayStatus
      .mockImplementationOnce(
        () => new Promise((resolve) => (resolveFirst = resolve))
      )
      .mockResolvedValue(relayStatus({ onlineDevices: 2 }))
    const { result } = renderHook(() => useRelayStatus())
    await waitFor(() => expect(api.getRelayStatus).toHaveBeenCalledTimes(1))

    emit(RELAY_STATUS_CHANGED_EVENT, null)
    await waitFor(() => expect(result.current.status?.onlineDevices).toBe(2))
    await act(async () => resolveFirst(relayStatus({ onlineDevices: 0 })))
    expect(result.current.status?.onlineDevices).toBe(2)
  })

  it("says null when the backend has no relay access", async () => {
    api.getRelayStatus.mockRejectedValue(new Error("unknown command"))
    const { result } = renderHook(() => useRelayStatus())
    await waitFor(() => expect(result.current.status).toBeNull())
  })

  it("asks nothing in a remote-desktop window", async () => {
    runtime.remote = true
    const { result } = renderHook(() => useRelayStatus())
    await act(async () => {})
    expect(result.current.status).toBeUndefined()
    expect(api.getRelayStatus).not.toHaveBeenCalled()
    expect(platform.subscribe).not.toHaveBeenCalled()
  })
})

describe("useDirectDevices", () => {
  const device: DirectDevice = {
    id: 1,
    name: "MacBook Air · Chrome",
    userAgent: "Mozilla/5.0 (Macintosh)",
    createdAt: 0,
    lastSeenAt: null,
    online: false,
    current: false,
  }

  /** A browser connecting or leaving (a removal closes its sockets) comes
   *  as a client count broadcast. */
  it("re-reads the list when the browsers on direct access change", async () => {
    const { result } = renderHook(() => useDirectDevices())
    await waitFor(() => expect(result.current.devices).toEqual([]))

    api.listDirectDevices.mockResolvedValue([{ ...device, online: true }])
    emit(DIRECT_ACCESS_CLIENTS_CHANGED_EVENT, { online: 1 })
    await waitFor(() => expect(result.current.devices?.[0]?.online).toBe(true))
  })

  it("says null when the first read fails", async () => {
    api.listDirectDevices.mockRejectedValue(new Error("forbidden"))
    const { result } = renderHook(() => useDirectDevices())
    await waitFor(() => expect(result.current.devices).toBeNull())
  })
})

describe("useDirectAccessClients", () => {
  it("reads the count, then takes it from each broadcast", async () => {
    api.getDirectAccessClients.mockResolvedValue({ online: 1 })
    const { result } = renderHook(() => useDirectAccessClients())
    await waitFor(() => expect(result.current).toBe(1))

    emit(DIRECT_ACCESS_CLIENTS_CHANGED_EVENT, { online: 3 })
    expect(result.current).toBe(3)
    // The broadcast carries the count: nothing re-read.
    expect(api.getDirectAccessClients).toHaveBeenCalledTimes(1)
  })
})

describe("useRelayApprovals", () => {
  it("follows the pending list, new requests and resolutions", async () => {
    api.listRelayApprovals.mockResolvedValue([approval("a")])
    const { result } = renderHook(() => useRelayApprovals())
    await waitFor(() => expect(result.current.map((r) => r.id)).toEqual(["a"]))

    emit(RELAY_APPROVAL_REQUESTED_EVENT, approval("b"))
    expect(result.current.map((r) => r.id)).toEqual(["a", "b"])

    emit(RELAY_APPROVAL_RESOLVED_EVENT, { id: "a" })
    expect(result.current.map((r) => r.id)).toEqual(["b"])
  })

  /** The list read was asked before the resolution went out: its stale
   *  snapshot must not bring the request back. */
  it("keeps a resolution heard while the list was being read", async () => {
    let resolveList!: (list: RelayApprovalRequest[]) => void
    api.listRelayApprovals.mockImplementationOnce(
      () => new Promise((resolve) => (resolveList = resolve))
    )
    const { result } = renderHook(() => useRelayApprovals())
    await waitFor(() => expect(api.listRelayApprovals).toHaveBeenCalled())

    emit(RELAY_APPROVAL_REQUESTED_EVENT, approval("b"))
    emit(RELAY_APPROVAL_RESOLVED_EVENT, { id: "a" })
    await act(async () => resolveList([approval("a"), approval("b")]))
    expect(result.current.map((r) => r.id)).toEqual(["b"])
  })

  /** Whether a request can be allowed follows the devices and relays: the
   *  re-read list's answer replaces the old one; the deadline stays. */
  it("re-reads pending requests when devices or relays change", async () => {
    const first = approval("a", { noCapacity: true })
    api.listRelayApprovals.mockResolvedValue([first])
    const { result } = renderHook(() => useRelayApprovals())
    await waitFor(() => expect(result.current).toHaveLength(1))
    expect(result.current[0].noCapacity).toBe(true)

    api.listRelayApprovals.mockResolvedValue([
      approval("a", { expiresAt: first.expiresAt + 5_000 }),
    ])
    emit(RELAY_DEVICES_CHANGED_EVENT, null)
    await waitFor(() => expect(result.current[0].noCapacity).toBe(false))
    expect(result.current[0].expiresAt).toBe(first.expiresAt)

    api.listRelayApprovals.mockResolvedValue([
      approval("a", { noCapacity: true }),
    ])
    emit(RELAY_STATUS_CHANGED_EVENT, null)
    await waitFor(() => expect(result.current[0].noCapacity).toBe(true))
  })

  it("asks nothing on device or relay changes with no request pending", async () => {
    renderHook(() => useRelayApprovals())
    await waitFor(() => expect(api.listRelayApprovals).toHaveBeenCalled())
    emit(RELAY_DEVICES_CHANGED_EVENT, null)
    emit(RELAY_STATUS_CHANGED_EVENT, null)
    await act(async () => {})
    expect(api.listRelayApprovals).toHaveBeenCalledTimes(1)
  })

  it("drops a request once its deadline passes", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const { result } = renderHook(() => useRelayApprovals())
    await act(async () => {})

    emit(
      RELAY_APPROVAL_REQUESTED_EVENT,
      approval("a", { expiresAt: Date.now() + 10_000 })
    )
    expect(result.current).toHaveLength(1)

    await act(async () => {
      vi.advanceTimersByTime(11_000)
    })
    expect(result.current).toHaveLength(0)
  })
})
