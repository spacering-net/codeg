import { act, renderHook } from "@testing-library/react"
import type { ReactNode } from "react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"

import { MobileLayoutProvider, type MobileLayout } from "./mobile-layout"
import { MobileNavigatorProvider, useMobileNavigator } from "./mobile-navigator"

function wrapper({ children }: { children: ReactNode }) {
  return <MobileNavigatorProvider>{children}</MobileNavigatorProvider>
}

function laidOut(layout: MobileLayout) {
  return function Wrapper({ children }: { children: ReactNode }) {
    return (
      <MobileLayoutProvider layout={layout}>
        <MobileNavigatorProvider>{children}</MobileNavigatorProvider>
      </MobileLayoutProvider>
    )
  }
}

const address = () => `${window.location.pathname}${window.location.search}`

/** jsdom's `history.back()` traverses asynchronously and then fires
 *  `popstate`; wait for it. */
async function back(nav: { back: () => void }) {
  await act(async () => {
    const popped = new Promise((resolve) =>
      window.addEventListener("popstate", resolve, { once: true })
    )
    nav.back()
    await popped
  })
}

beforeEach(() => {
  resetAppWorkspaceStore()
  window.history.replaceState(null, "", "/mobile?tab=conversations")
})

describe("useMobileNavigator", () => {
  it("writes an entry parameter's place into the address on arrival, before its bridge takes the parameter", () => {
    window.history.replaceState({ kept: 1 }, "", "/mobile?pa=settings")
    const { result } = renderHook(useMobileNavigator, { wrapper })
    expect(address()).toBe("/mobile?tab=assistant&pa=settings")
    expect(window.history.state).toEqual({ kept: 1 })
    // The bridge takes `pa`; the place stays.
    act(() => {
      window.history.replaceState(
        window.history.state,
        "",
        "/mobile?tab=assistant"
      )
      window.dispatchEvent(new PopStateEvent("popstate"))
    })
    expect(result.current.location).toEqual({ tab: "assistant", view: null })
  })

  it("reads the place from the address", () => {
    const { result } = renderHook(useMobileNavigator, { wrapper })
    expect(result.current.location).toEqual({
      tab: "conversations",
      view: null,
    })
  })

  it("pushes a screen and goes back to the root it came from", async () => {
    const { result } = renderHook(useMobileNavigator, { wrapper })
    act(() => result.current.push({ v: "conv", id: 7 }))
    expect(address()).toBe("/mobile?tab=conversations&v=conv&id=7")
    expect(result.current.location.view).toEqual({ v: "conv", id: 7 })
    await back(result.current)
    expect(address()).toBe("/mobile?tab=conversations")
    expect(result.current.location.view).toBeNull()
  })

  it("goes back in one tap after a drawer on the screen was closed without a back", async () => {
    const { result } = renderHook(useMobileNavigator, { wrapper })
    act(() => result.current.push({ v: "conv", id: 7 }))
    // A drawer opened and closed with its own button: its history entry
    // stays behind (see `useHistoryBackDismiss`).
    const drawer = renderHook(
      ({ open }: { open: boolean }) => useHistoryBackDismiss(open, () => {}),
      { initialProps: { open: true } }
    )
    drawer.rerender({ open: false })
    expect(address()).toBe("/mobile?tab=conversations&v=conv&id=7")
    await back(result.current)
    expect(address()).toBe("/mobile?tab=conversations")
    expect(result.current.location.view).toBeNull()
    drawer.unmount()
  })

  it("goes to the root in place from a screen opened cold", () => {
    window.history.replaceState(null, "", "/mobile?tab=settings&v=conv&id=7")
    const { result } = renderHook(useMobileNavigator, { wrapper })
    const length = window.history.length
    act(() => result.current.back())
    expect(address()).toBe("/mobile?tab=settings")
    expect(window.history.length).toBe(length)
  })

  it("goes up a Settings page's levels one at a time when opened cold", () => {
    window.history.replaceState(
      null,
      "",
      "/mobile?tab=settings&v=settings&s=agents&sub=codex%2Fcodex%40work"
    )
    const { result } = renderHook(useMobileNavigator, { wrapper })
    act(() => result.current.back())
    expect(address()).toBe("/mobile?tab=settings&v=settings&s=agents&sub=codex")
    act(() => result.current.back())
    expect(address()).toBe("/mobile?tab=settings&v=settings&s=agents")
    act(() => result.current.back())
    expect(address()).toBe("/mobile?tab=settings")
  })

  it("leaves a Settings page at once where its levels are side by side", () => {
    window.history.replaceState(
      null,
      "",
      "/mobile?tab=settings&v=settings&s=agents&sub=codex"
    )
    const { result } = renderHook(useMobileNavigator, {
      wrapper: laidOut("wide"),
    })
    act(() => result.current.back())
    expect(address()).toBe("/mobile?tab=settings")
  })

  it("leaves nothing of a screen opened cold behind, its closed drawer's entry included", async () => {
    window.history.replaceState(null, "", "/mobile?tab=settings&v=conv&id=7")
    const { result } = renderHook(useMobileNavigator, { wrapper })
    const drawer = renderHook(
      ({ open }: { open: boolean }) => useHistoryBackDismiss(open, () => {}),
      { initialProps: { open: true } }
    )
    drawer.rerender({ open: false })
    await back(result.current)
    expect(address()).toBe("/mobile?tab=settings")
    expect(result.current.location.view).toBeNull()
    // The entry the screen was on, not the one above it.
    expect(window.history.state).not.toHaveProperty("codegBackDismissDepth")
    drawer.unmount()
  })

  it("switches tabs without stacking them", () => {
    const { result } = renderHook(useMobileNavigator, { wrapper })
    const length = window.history.length
    act(() => result.current.switchTab("conversations"))
    act(() => result.current.switchTab("settings"))
    expect(address()).toBe("/mobile?tab=settings")
    expect(window.history.length).toBe(length)
  })

  it("replaces the top screen", async () => {
    const { result } = renderHook(useMobileNavigator, { wrapper })
    act(() => result.current.push({ v: "new", folderId: 3, chat: false }))
    act(() => result.current.replace({ v: "conv", id: 9 }))
    expect(address()).toBe("/mobile?tab=conversations&v=conv&id=9")
    await back(result.current)
    expect(address()).toBe("/mobile?tab=conversations")
  })

  it("goes back in one tap from a sent draft whose drawer was closed without a back", async () => {
    const { result } = renderHook(useMobileNavigator, { wrapper })
    act(() => result.current.push({ v: "new", folderId: 3, chat: false }))
    // The draft's drawer opened and closed with its ✕: its entry stays.
    const drawer = renderHook(
      ({ open }: { open: boolean }) => useHistoryBackDismiss(open, () => {}),
      { initialProps: { open: true } }
    )
    drawer.rerender({ open: false })
    // The first message sent: the draft's place becomes the conversation's,
    // on the same entry — the leftover's marker with it.
    act(() => result.current.replace({ v: "conv", id: 9 }))
    expect(address()).toBe("/mobile?tab=conversations&v=conv&id=9")
    await back(result.current)
    expect(address()).toBe("/mobile?tab=conversations")
    expect(result.current.location.view).toBeNull()
    drawer.unmount()
  })

  it("pushes no entry for the place already shown", () => {
    const { result } = renderHook(useMobileNavigator, { wrapper })
    act(() => result.current.push({ v: "conv", id: 7 }))
    const length = window.history.length
    act(() => result.current.push({ v: "conv", id: 7 }))
    expect(window.history.length).toBe(length)
  })
})

describe("the iOS app's swipe back", () => {
  /** Whether the page took it. */
  const swipe = () =>
    !window.dispatchEvent(new Event("codeg:native-back", { cancelable: true }))

  it("closes an open drawer, on a screen opened cold too", async () => {
    window.history.replaceState(null, "", "/mobile?tab=settings&v=conv&id=7")
    const { result } = renderHook(useMobileNavigator, { wrapper })
    const onDismiss = vi.fn()
    const drawer = renderHook(() => useHistoryBackDismiss(true, onDismiss))
    await back({ back: () => expect(swipe()).toBe(true) })
    expect(onDismiss).toHaveBeenCalledTimes(1)
    expect(result.current.location.view).toEqual({ v: "conv", id: 7 })
    drawer.unmount()
  })

  it("steps over what a closed drawer left", async () => {
    const { result } = renderHook(useMobileNavigator, { wrapper })
    act(() => result.current.push({ v: "conv", id: 7 }))
    const drawer = renderHook(
      ({ open }: { open: boolean }) => useHistoryBackDismiss(open, () => {}),
      { initialProps: { open: true } }
    )
    drawer.rerender({ open: false })
    await back({ back: () => expect(swipe()).toBe(true) })
    expect(address()).toBe("/mobile?tab=conversations")
    drawer.unmount()
  })

  it("goes to the root from a screen opened cold, and stays on a root", () => {
    window.history.replaceState(null, "", "/mobile?tab=settings&v=conv&id=7")
    renderHook(useMobileNavigator, { wrapper })
    act(() => expect(swipe()).toBe(true))
    expect(address()).toBe("/mobile?tab=settings")
    act(() => expect(swipe()).toBe(true))
    expect(address()).toBe("/mobile?tab=settings")
  })
})

describe("the search in the place of the list", () => {
  it("is opened from the list and goes back to it", async () => {
    const { result } = renderHook(useMobileNavigator, { wrapper })
    act(() => result.current.openSearch())
    expect(address()).toBe("/mobile?tab=conversations&search=1")
    // There already: no second entry.
    const length = window.history.length
    act(() => result.current.openSearch())
    expect(window.history.length).toBe(length)
    await back({ back: () => result.current.closeSearch() })
    expect(address()).toBe("/mobile?tab=conversations")
  })

  it("is what a conversation opened from it goes back to", async () => {
    const { result } = renderHook(useMobileNavigator, { wrapper })
    act(() => result.current.openSearch())
    act(() => result.current.push({ v: "conv", id: 7 }))
    expect(address()).toBe("/mobile?tab=conversations&search=1&v=conv&id=7")
    await back(result.current)
    expect(address()).toBe("/mobile?tab=conversations&search=1")
    await back(result.current)
    expect(address()).toBe("/mobile?tab=conversations")
  })

  it("is one level of its own when the address is opened cold", () => {
    window.history.replaceState(
      null,
      "",
      "/mobile?tab=conversations&search=1&v=conv&id=7"
    )
    const { result } = renderHook(useMobileNavigator, { wrapper })
    const length = window.history.length
    act(() => result.current.back())
    expect(address()).toBe("/mobile?tab=conversations&search=1")
    // The iOS app's swipe back takes it too.
    act(() => {
      window.dispatchEvent(new Event("codeg:native-back", { cancelable: true }))
    })
    expect(address()).toBe("/mobile?tab=conversations")
    expect(window.history.length).toBe(length)
  })

  it("goes with a tab chosen from it, its own included", () => {
    const { result } = renderHook(useMobileNavigator, { wrapper })
    act(() => result.current.openSearch())
    act(() => result.current.switchTab("conversations"))
    expect(address()).toBe("/mobile?tab=conversations")
    act(() => result.current.openSearch())
    act(() => result.current.switchTab("settings"))
    expect(address()).toBe("/mobile?tab=settings")
  })

  it("leaves the conversation beside it, side by side", async () => {
    const { result } = renderHook(useMobileNavigator, {
      wrapper: laidOut("wide"),
    })
    act(() => result.current.push({ v: "conv", id: 7 }))
    act(() => result.current.openSearch())
    expect(address()).toBe("/mobile?tab=conversations&search=1&v=conv&id=7")
    await back({ back: () => result.current.closeSearch() })
    expect(address()).toBe("/mobile?tab=conversations&v=conv&id=7")
    act(() => result.current.openSearch())
    await back({ back: () => result.current.switchTab("conversations") })
    expect(address()).toBe("/mobile?tab=conversations&v=conv&id=7")
    // Opened and closed twice, it left no entry a back would show nothing for.
    await back(result.current)
    expect(address()).toBe("/mobile?tab=conversations")
  })

  it("does not come back empty once it was closed", async () => {
    const { result } = renderHook(useMobileNavigator, {
      wrapper: laidOut("wide"),
    })
    act(() => result.current.openSearch())
    act(() => result.current.push({ v: "conv", id: 7 }))
    act(() => result.current.closeSearch())
    expect(address()).toBe("/mobile?tab=conversations&v=conv&id=7")
    await back(result.current)
    expect(address()).toBe("/mobile?tab=conversations")
  })

  it("opens beside a conversation another tab's address has", () => {
    window.history.replaceState(null, "", "/mobile?tab=settings&v=conv&id=7")
    const { result } = renderHook(useMobileNavigator, {
      wrapper: laidOut("split"),
    })
    act(() => result.current.openSearch())
    expect(address()).toBe("/mobile?tab=conversations&search=1&v=conv&id=7")
  })

  it("stays when the conversation beside it is deleted", async () => {
    const { result } = renderHook(useMobileNavigator, {
      wrapper: laidOut("wide"),
    })
    act(() => result.current.push({ v: "conv", id: 7 }))
    act(() => result.current.openSearch())
    act(() => useAppWorkspaceStore.getState().applyConversationRemove(7))
    act(() => result.current.back())
    expect(address()).toBe("/mobile?tab=conversations&search=1")
    // Closed, it does not bring back the deleted one from the entry below.
    await back({ back: () => result.current.closeSearch() })
    expect(address()).toBe("/mobile?tab=conversations")
  })
})

describe("useMobileNavigator, side by side", () => {
  it("brings back what a tab showed last when switched back to", () => {
    const { result } = renderHook(useMobileNavigator, {
      wrapper: laidOut("split"),
    })
    act(() => result.current.push({ v: "conv", id: 7 }))
    act(() => result.current.switchTab("settings"))
    expect(address()).toBe("/mobile?tab=settings")
    act(() => result.current.push({ v: "page", route: "forge", ext: null }))
    act(() => result.current.switchTab("conversations"))
    expect(address()).toBe("/mobile?tab=conversations&v=conv&id=7")
    act(() => result.current.switchTab("settings"))
    expect(address()).toBe("/mobile?tab=settings&v=page&route=forge")
  })

  it("brings back the Settings page a tab showed last, drill-down and all", () => {
    const { result } = renderHook(useMobileNavigator, {
      wrapper: laidOut("wide"),
    })
    act(() => result.current.switchTab("settings"))
    act(() =>
      result.current.push({ v: "settings", section: "agents", sub: null })
    )
    act(() =>
      result.current.push({
        v: "settings",
        section: "agents",
        sub: "claude_code",
      })
    )
    act(() => result.current.switchTab("conversations"))
    expect(address()).toBe("/mobile?tab=conversations")
    act(() => result.current.switchTab("settings"))
    expect(address()).toBe(
      "/mobile?tab=settings&v=settings&s=agents&sub=claude_code"
    )
    expect(result.current.location.view).toEqual({
      v: "settings",
      section: "agents",
      sub: "claude_code",
    })
  })

  it("leaves the tab shown as it is — the screen's own, whatever the address's", () => {
    window.history.replaceState(null, "", "/mobile?tab=tasks&v=conv&id=7")
    const { result } = renderHook(useMobileNavigator, {
      wrapper: laidOut("wide"),
    })
    act(() => result.current.switchTab("conversations"))
    expect(address()).toBe("/mobile?tab=tasks&v=conv&id=7")
  })

  it("does not bring back a draft, the task settings or a deleted conversation", () => {
    const { result } = renderHook(useMobileNavigator, {
      wrapper: laidOut("split"),
    })
    act(() => result.current.push({ v: "conv", id: 7 }))
    act(() => result.current.push({ v: "new", folderId: 3, chat: false }))
    act(() => result.current.switchTab("assistant"))
    // The conversation before the draft is what the tab had last.
    act(() => result.current.switchTab("conversations"))
    expect(address()).toBe("/mobile?tab=conversations&v=conv&id=7")
    act(() => result.current.switchTab("tasks"))
    act(() => result.current.push({ v: "task-settings", folderId: "global" }))
    act(() => useAppWorkspaceStore.getState().applyConversationRemove(7))
    act(() => result.current.switchTab("conversations"))
    expect(address()).toBe("/mobile?tab=conversations")
  })

  it("goes to the tasks' page from their settings", () => {
    window.history.replaceState(
      null,
      "",
      "/mobile?tab=tasks&v=task-settings&folderId=global"
    )
    const { result } = renderHook(useMobileNavigator, {
      wrapper: laidOut("split"),
    })
    act(() => result.current.switchTab("tasks"))
    expect(address()).toBe("/mobile?tab=tasks")
  })

  it("keeps a phone's tabs bare", () => {
    const { result } = renderHook(useMobileNavigator, { wrapper })
    act(() => result.current.push({ v: "conv", id: 7 }))
    act(() => result.current.switchTab("settings"))
    act(() => result.current.switchTab("conversations"))
    expect(address()).toBe("/mobile?tab=conversations")
  })
})
