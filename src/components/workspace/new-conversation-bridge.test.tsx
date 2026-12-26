import { act, cleanup, render } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  hydrated: { folders: true, tabs: true },
  folderId: 7 as number | null,
  openConversations: vi.fn(),
  openNewConversationTab: vi.fn(),
  openChatModeTab: vi.fn(),
}))

vi.mock("@/stores/app-workspace-store", () => {
  const state = () => ({
    foldersHydrated: h.hydrated.folders,
    getFolder: (id: number) =>
      id === 7 ? { id: 7, path: "/work/app" } : undefined,
  })
  return {
    useAppWorkspaceStore: Object.assign(
      (pick: (s: ReturnType<typeof state>) => unknown) => pick(state()),
      { getState: state }
    ),
  }
})
vi.mock("@/stores/tab-store", () => {
  const state = () => ({ tabsHydrated: h.hydrated.tabs })
  return {
    useTabStore: Object.assign(
      (pick: (s: ReturnType<typeof state>) => unknown) => pick(state()),
      { getState: state }
    ),
    windowPlaceOf: () => ({ folderId: h.folderId }),
  }
})
vi.mock("@/contexts/tab-context", () => ({
  useTabActions: () => ({
    openNewConversationTab: h.openNewConversationTab,
    openChatModeTab: h.openChatModeTab,
  }),
}))
vi.mock("@/contexts/workbench-route-context", () => ({
  useWorkbenchRoute: () => ({ openConversations: h.openConversations }),
}))

import { openNewConversation } from "@/lib/new-conversation-open"

import { NewConversationBridge } from "./new-conversation-bridge"

/** Renders it, and lets what waits for the tabs run. */
async function settle(show: () => void) {
  await act(async () => show())
}

beforeEach(() => {
  h.hydrated = { folders: true, tabs: true }
  h.folderId = 7
  h.openConversations.mockClear()
  h.openNewConversationTab.mockClear()
  h.openChatModeTab.mockClear()
})

afterEach(() => {
  cleanup()
  window.history.replaceState(null, "", "/")
})

describe("NewConversationBridge", () => {
  it("starts one with the agent asked for, in the folder that is open", async () => {
    await settle(() => render(<NewConversationBridge />))
    expect(h.openNewConversationTab).not.toHaveBeenCalled()
    await act(() => openNewConversation("codex"))
    expect(h.openConversations).toHaveBeenCalled()
    expect(h.openNewConversationTab.mock.calls).toEqual([
      [7, "/work/app", { forceAgent: "codex" }],
    ])
  })

  it("starts one without a folder when none is open", async () => {
    h.folderId = null
    await settle(() => render(<NewConversationBridge />))
    await act(() => openNewConversation("codex"))
    expect(h.openChatModeTab).toHaveBeenCalledWith({ forceAgent: "codex" })
    expect(h.openNewConversationTab).not.toHaveBeenCalled()
  })

  it("starts the one in the address once the tabs are back", async () => {
    h.hydrated = { folders: true, tabs: false }
    window.history.replaceState(
      null,
      "",
      "/workspace?newConversation=custom%3Agoose"
    )
    let view!: ReturnType<typeof render>
    await settle(() => {
      view = render(<NewConversationBridge />)
    })
    expect(window.location.search).toBe("")
    expect(h.openNewConversationTab).not.toHaveBeenCalled()
    h.hydrated = { folders: true, tabs: true }
    await settle(() => view.rerender(<NewConversationBridge />))
    expect(h.openNewConversationTab.mock.calls).toEqual([
      [7, "/work/app", { forceAgent: "custom:goose" }],
    ])
  })
})
