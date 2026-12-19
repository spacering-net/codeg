// A tapped push notification, forwarded by the Shell, opens its conversation:
// in place in the workspace, or by loading the workspace from any other page.

import { renderHook } from "@testing-library/react"
import {
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  vi,
  type MockInstance,
} from "vitest"

const h = vi.hoisted(() => ({
  getFolderConversation: vi.fn(),
  openTab: vi.fn(),
  addFolderToWorkspaceById: vi.fn(),
  call: vi.fn(),
  readyCallbacks: new Set<() => void>(),
}))

vi.mock("@/lib/api", () => ({
  getFolderConversation: (...args: unknown[]) =>
    h.getFolderConversation(...args),
}))
vi.mock("@/lib/transport", () => ({
  // A browser: where the deep link lands follows the UI pick (mobile-ui).
  isDesktop: () => false,
  getTransport: () => ({
    call: (...args: unknown[]) => h.call(...args),
    onReady: (callback: () => void) => {
      h.readyCallbacks.add(callback)
      return () => h.readyCallbacks.delete(callback)
    },
  }),
}))
// The real stores pull in the whole workspace; the opener only reads these.
vi.mock("@/stores/tab-store", async () => {
  const { create } = await import("zustand")
  return {
    useTabStore: create(() => ({ tabsHydrated: false, openTab: h.openTab })),
  }
})
vi.mock("@/stores/app-workspace-store", async () => {
  const { create } = await import("zustand")
  return {
    useAppWorkspaceStore: create(() => ({
      foldersHydrated: false,
      folders: [] as { id: number }[],
      addFolderToWorkspaceById: h.addFolderToWorkspaceById,
    })),
  }
})

import { UI_MODE_STORAGE_KEY } from "@/lib/mobile-ui"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useTabStore } from "@/stores/tab-store"
import { useWorkbenchRouteStore } from "@/stores/workbench-route-store"

import { appNavigation } from "./open-app-path"
import {
  conversationDeepLink,
  openConversationFromShell,
  takeCarriedConversation,
} from "./open-conversation"
import { relayPushHandles, resetRelayPushStateForTests } from "./push-state"
import { FakeShellLink, enterRelayShell, leaveRelayShell } from "./testing"
import { useRelayShellBridge } from "./use-relay-shell-bridge"

const SUMMARY = { id: 42, folder_id: 3, agent_type: "claude_code" }

let assign: MockInstance<(url: string) => void>

function workspaceReady() {
  useWorkbenchRouteStore.setState({ route: "conversations" })
  useTabStore.setState({ tabsHydrated: true })
  useAppWorkspaceStore.setState({
    foldersHydrated: true,
    folders: [{ id: 3 }] as never,
  })
}

beforeEach(() => {
  h.getFolderConversation.mockReset()
  h.getFolderConversation.mockImplementation(async (id: number) => {
    if (id === SUMMARY.id) return { summary: SUMMARY, turns: [] }
    throw new Error(`Conversation not found: ${id}`)
  })
  h.openTab.mockReset()
  h.addFolderToWorkspaceById.mockReset()
  h.addFolderToWorkspaceById.mockImplementation(async (id: number) => {
    useAppWorkspaceStore.setState({ folders: [{ id }] as never })
    return { id }
  })
  h.call.mockReset()
  h.call.mockResolvedValue({
    subscribed: true,
    events: ["turn_complete"],
    hideContent: false,
    lastOkAt: null,
    lastError: null,
    expired: false,
  })
  assign = vi.spyOn(appNavigation, "assign").mockImplementation(() => {})
  useWorkbenchRouteStore.setState({ route: null, openConversations: null })
  useTabStore.setState({ tabsHydrated: false })
  useAppWorkspaceStore.setState({ foldersHydrated: false, folders: [] })
  window.history.replaceState({}, "", "/workspace")
  sessionStorage.clear()
})

afterEach(() => {
  vi.restoreAllMocks()
  leaveRelayShell()
  resetRelayPushStateForTests()
  window.history.replaceState({}, "", "/")
})

describe("openConversationFromShell", () => {
  it("opens the conversation as a tab in its folder", async () => {
    workspaceReady()

    await openConversationFromShell(42)

    expect(h.getFolderConversation).toHaveBeenCalledWith(42, { tailTurns: 1 })
    expect(h.openTab).toHaveBeenCalledWith(3, 42, "claude_code", true)
    expect(h.addFolderToWorkspaceById).not.toHaveBeenCalled()
    expect(assign).not.toHaveBeenCalled()
  })

  it("brings the conversations to the front even for the active tab", async () => {
    workspaceReady()
    const openConversations = vi.fn()
    // The tab is already active behind the assistants view: activating it
    // again changes nothing the route follows.
    useWorkbenchRouteStore.setState({
      route: "personalAgent",
      openConversations,
    })

    await openConversationFromShell(42)

    expect(openConversations).toHaveBeenCalledTimes(1)
    expect(h.openTab).toHaveBeenCalledWith(3, 42, "claude_code", true)
  })

  it("waits for the workspace to come up on a cold start", async () => {
    window.history.replaceState({}, "", "/")

    const done = openConversationFromShell(42)
    await vi.waitFor(() => expect(h.getFolderConversation).toHaveBeenCalled())
    // Give the opener every chance to act too early.
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(h.openTab).not.toHaveBeenCalled()

    workspaceReady()
    await done

    expect(h.openTab).toHaveBeenCalledWith(3, 42, "claude_code", true)
    expect(assign).not.toHaveBeenCalled()
  })

  it("adds the conversation's folder to the workspace first", async () => {
    workspaceReady()
    useAppWorkspaceStore.setState({ folders: [] })

    await openConversationFromShell(42)

    expect(h.addFolderToWorkspaceById).toHaveBeenCalledWith(3)
    expect(h.openTab).toHaveBeenCalledWith(3, 42, "claude_code", true)
  })

  it("stays on the home page for a conversation that is gone", async () => {
    workspaceReady()

    await openConversationFromShell(77)

    expect(h.openTab).not.toHaveBeenCalled()
    expect(assign).not.toHaveBeenCalled()
  })

  it("loads the workspace with the deep link from another page", async () => {
    window.history.replaceState({}, "", "/settings")

    await openConversationFromShell(42)

    expect(assign).toHaveBeenCalledWith(conversationDeepLink(SUMMARY))
    expect(assign.mock.calls[0][0]).toBe(
      "/workspace?folderId=3&conversationId=42&agent=claude_code"
    )
    expect(h.openTab).not.toHaveBeenCalled()
  })

  it("opens the conversation as a tab on the phone UI too", async () => {
    window.history.replaceState({}, "", "/mobile?tab=conversations")
    workspaceReady()

    await openConversationFromShell(42)

    expect(h.openTab).toHaveBeenCalledWith(3, 42, "claude_code", true)
    expect(assign).not.toHaveBeenCalled()
  })

  it("loads the phone UI with the deep link from another page on a phone", async () => {
    localStorage.setItem(UI_MODE_STORAGE_KEY, "mobile")
    window.history.replaceState({}, "", "/settings/appearance")

    try {
      await openConversationFromShell(42)
    } finally {
      localStorage.removeItem(UI_MODE_STORAGE_KEY)
    }

    expect(assign).toHaveBeenCalledWith(
      "/mobile?folderId=3&conversationId=42&agent=claude_code"
    )
    expect(h.openTab).not.toHaveBeenCalled()
  })

  it("carries a tap on a phone's home page over to the phone UI", async () => {
    localStorage.setItem(UI_MODE_STORAGE_KEY, "mobile")
    window.history.replaceState({}, "", "/")
    try {
      await openConversationFromShell(42)
    } finally {
      localStorage.removeItem(UI_MODE_STORAGE_KEY)
    }

    // The home page is about to load /mobile in full: nothing is opened or
    // loaded here, the tap waits for the next document.
    expect(h.getFolderConversation).not.toHaveBeenCalled()
    expect(h.openTab).not.toHaveBeenCalled()
    expect(assign).not.toHaveBeenCalled()
    expect(takeCarriedConversation()).toBe(42)
    expect(takeCarriedConversation()).toBeNull()
  })

  it("drops a carried tap that is too old", () => {
    sessionStorage.setItem(
      "codeg:relay-open-conversation",
      JSON.stringify({ id: 42, at: Date.now() - 60_000 })
    )
    expect(takeCarriedConversation()).toBeNull()
    expect(sessionStorage.getItem("codeg:relay-open-conversation")).toBeNull()
  })

  it("opens the home page from another page when the conversation is gone", async () => {
    window.history.replaceState({}, "", "/settings")

    await openConversationFromShell(77)

    expect(assign).toHaveBeenCalledWith("/")
  })

  it("opens taps in the order they came", async () => {
    workspaceReady()
    h.getFolderConversation.mockImplementation(async (id: number) => {
      // The first lookup is the slow one.
      if (id === 1) await new Promise((resolve) => setTimeout(resolve, 20))
      return { summary: { ...SUMMARY, id }, turns: [] }
    })

    await Promise.all([
      openConversationFromShell(1),
      openConversationFromShell(2),
    ])

    expect(h.openTab.mock.calls.map((args) => args[1])).toEqual([1, 2])
  })
})

describe("useRelayShellBridge", () => {
  it("opens the conversation the Shell names over the port", async () => {
    workspaceReady()
    const link = new FakeShellLink()
    enterRelayShell(link)

    renderHook(() => useRelayShellBridge())
    await vi.waitFor(() => expect(link.eventListenerCount()).toBe(1))
    link.deliverEvent({ type: "open-conversation", conversationId: 42 })

    await vi.waitFor(() =>
      expect(h.openTab).toHaveBeenCalledWith(3, 42, "claude_code", true)
    )
  })

  it("opens a tap carried over from the home page once the phone UI is up", async () => {
    window.history.replaceState({}, "", "/mobile")
    workspaceReady()
    sessionStorage.setItem(
      "codeg:relay-open-conversation",
      JSON.stringify({ id: 42, at: Date.now() })
    )
    enterRelayShell(new FakeShellLink())

    renderHook(() => useRelayShellBridge())

    await vi.waitFor(() =>
      expect(h.openTab).toHaveBeenCalledWith(3, 42, "claude_code", true)
    )
    expect(sessionStorage.getItem("codeg:relay-open-conversation")).toBeNull()
  })

  it("reads this device's push status at start", async () => {
    enterRelayShell(new FakeShellLink())

    renderHook(() => useRelayShellBridge())

    await vi.waitFor(() => expect(relayPushHandles("turn_complete")).toBe(true))
    expect(h.call).toHaveBeenCalledWith("push_get_status")
  })

  it("leaves pushed events to the push until a read succeeds, retrying when the transport is ready", async () => {
    enterRelayShell(new FakeShellLink())
    h.call.mockRejectedValueOnce(new Error("offline"))

    const { unmount } = renderHook(() => useRelayShellBridge())
    await vi.waitFor(() => expect(h.call).toHaveBeenCalledTimes(1))
    await new Promise((resolve) => setTimeout(resolve, 0))
    // Unknown: a device that takes push must not alert twice.
    expect(relayPushHandles("turn_complete")).toBe(true)

    h.call.mockResolvedValueOnce({
      subscribed: false,
      events: [],
      hideContent: false,
      lastOkAt: null,
      lastError: null,
      expired: false,
    })
    for (const callback of h.readyCallbacks) callback()
    await vi.waitFor(() =>
      expect(relayPushHandles("turn_complete")).toBe(false)
    )
    expect(h.call).toHaveBeenCalledTimes(2)

    unmount()
    expect(h.readyCallbacks.size).toBe(0)
  })

  it("stops listening when unmounted", async () => {
    workspaceReady()
    const link = new FakeShellLink()
    enterRelayShell(link)

    const { unmount } = renderHook(() => useRelayShellBridge())
    await vi.waitFor(() => expect(link.eventListenerCount()).toBe(1))
    unmount()

    expect(link.eventListenerCount()).toBe(0)
  })

  it("does nothing outside the Shell", async () => {
    renderHook(() => useRelayShellBridge())
    await new Promise((resolve) => setTimeout(resolve, 0))

    expect(h.call).not.toHaveBeenCalled()
    expect(h.openTab).not.toHaveBeenCalled()
  })
})
