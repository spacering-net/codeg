import { renderHook } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { setBrowserDrawerPage } from "@/lib/browser/browser-drawer-page"

/**
 * What `withLivePage` acts on, from a full-page route.
 *
 * On those routes (the assistant page, the task board, a canvas) the only
 * place a page is drawn is the transcript's side panel popup. Acting on "the
 * first live tab" there is how a hand-off ended up arming a picker on a tab
 * the file column holds off screen: the person saw nothing, and the click they
 * then gave the conversation went to a page they could not see behind it.
 */

const mocks = vi.hoisted(() => ({
  open: vi.fn(),
  openBrowserTab: vi.fn(() => "browser:new"),
  listTabs: vi.fn(),
  // The assistant page paints over the conversations route but the route still
  // answers "conversations": the file column is there, under the page.
  conversations: { value: false },
}))

vi.mock("@/lib/browser/use-browser-capabilities", () => ({
  useBrowserCapabilities: () => ({ available: true }),
}))
vi.mock("@/contexts/workbench-route-context", () => ({
  useOptionalWorkbenchRoute: () => ({
    isConversations: mocks.conversations.value,
    openConversations: vi.fn(),
  }),
}))
vi.mock("@/contexts/workspace-context", () => ({
  useOptionalWorkspaceActions: () => ({ openBrowserTab: mocks.openBrowserTab }),
}))
vi.mock("@/components/message/session-viewer-host-context", () => ({
  useSessionViewerHost: () => ({ open: mocks.open }),
}))
vi.mock("@/lib/browser/browser-api", () => ({
  browserListTabs: mocks.listTabs,
}))

import { useBrowserSurface } from "./use-browser-surface"

function liveTab(tabId: string, url: string) {
  return { tabId, url, loading: false }
}

describe("acting on a page from a full-page route", () => {
  beforeEach(() => {
    setBrowserDrawerPage(null)
    mocks.conversations.value = false
    mocks.open.mockReset()
    mocks.openBrowserTab.mockClear()
    mocks.listTabs.mockReset()
    mocks.listTabs.mockResolvedValue([])
  })

  it("arms on the page the popup draws, not on a tab it does not", async () => {
    // A workspace tab is live but off screen; the popup draws another.
    mocks.listTabs.mockResolvedValue([
      liveTab("off-screen", "https://example.com/a"),
      liveTab("popup-page", "https://example.com/b"),
    ])
    setBrowserDrawerPage({
      url: "https://example.com/b",
      workspaceTabId: "browser:popup-page",
    })
    const { result } = renderHook(() => useBrowserSurface())
    const action = vi.fn()

    const acted = await result.current.withLivePage(action)

    expect(acted).toBe(true)
    expect(action).toHaveBeenCalledWith("popup-page")
    // Nothing had to be opened, and no other tab was even considered.
    expect(mocks.open).not.toHaveBeenCalled()
    expect(mocks.listTabs).not.toHaveBeenCalled()
  })

  it("opens the popup first when it draws nothing, and arms on what it drew", async () => {
    // The backend's tab only exists after the popup shows it: the wait polls
    // for the page, then for its surface.
    mocks.listTabs.mockImplementation(async () => [
      liveTab("opened", "https://example.com/c"),
    ])
    mocks.open.mockImplementation(() => {
      setBrowserDrawerPage({
        url: "https://example.com/c",
        workspaceTabId: "browser:opened",
      })
    })
    const { result } = renderHook(() => useBrowserSurface())
    const action = vi.fn()

    const acted = await result.current.withLivePage(action, {
      url: "https://example.com/c",
    })

    expect(acted).toBe(true)
    expect(mocks.open).toHaveBeenCalledWith({
      kind: "browser",
      url: "https://example.com/c",
    })
    expect(action).toHaveBeenCalledWith("opened")
  })

  it("gives up rather than arming on a page it could not put on screen", async () => {
    const { result } = renderHook(() => useBrowserSurface())
    const action = vi.fn()

    const acted = await result.current.withLivePage(action, {
      timeoutMs: 150,
    })

    expect(acted).toBe(false)
    expect(action).not.toHaveBeenCalled()
  })

  it("acts on the popup even where the route still says conversations", async () => {
    // The assistant page: the route answers "conversations" because the file
    // column is mounted under it, so the policy alone would pick that column —
    // a tab painted behind the page. The popup is what the person is looking
    // at, so it is what a pick or a screenshot must act on.
    mocks.conversations.value = true
    mocks.listTabs.mockResolvedValue([
      liveTab("column-tab", "https://example.com/behind"),
      liveTab("popup-page", "https://example.com/seen"),
    ])
    setBrowserDrawerPage({
      url: "https://example.com/seen",
      workspaceTabId: "browser:popup-page",
    })
    const { result } = renderHook(() => useBrowserSurface())
    const action = vi.fn()

    const acted = await result.current.withLivePage(action)

    expect(acted).toBe(true)
    expect(action).toHaveBeenCalledWith("popup-page")
    expect(mocks.openBrowserTab).not.toHaveBeenCalled()
  })
})
