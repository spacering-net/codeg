import { act, render } from "@testing-library/react"
import { useEffect } from "react"
import { afterEach, beforeEach, describe, expect, it } from "vitest"

import {
  useWorkbenchRoute,
  WorkbenchRouteProvider,
} from "@/contexts/workbench-route-context"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"
import { useExtensionsStore } from "@/stores/extensions-store"
import {
  __setTabStoreLocalModeForTests,
  resetTabStore,
  useTabStore,
} from "@/stores/tab-store"

import { MobileNavigatorProvider } from "./mobile-navigator"
import { MobileRouteBridge } from "./mobile-route-bridge"

const probe: { route: ReturnType<typeof useWorkbenchRoute> | null } = {
  route: null,
}
function Probe() {
  const value = useWorkbenchRoute()
  useEffect(() => {
    probe.route = value
  })
  return null
}
const route = () => probe.route!

function renderBridge() {
  return render(
    <MobileNavigatorProvider>
      <WorkbenchRouteProvider>
        <MobileRouteBridge />
        <Probe />
      </WorkbenchRouteProvider>
    </MobileNavigatorProvider>
  )
}

function go(search: string) {
  act(() => {
    window.history.replaceState(null, "", `/mobile${search}`)
    window.dispatchEvent(new PopStateEvent("popstate"))
  })
}

const flush = () => act(async () => {})
const search = () => window.location.search

function openConversation(id: number) {
  useTabStore.getState().openTab(1, id, "codex", true, `C${id}`)
}
const tabIdOf = (id: number) =>
  useTabStore.getState().tabs.find((tab) => tab.conversationId === id)!.id

beforeEach(() => {
  __setTabStoreLocalModeForTests(true)
  resetTabStore()
  resetAppWorkspaceStore()
  useAppWorkspaceStore.setState({
    folders: [{ id: 1, name: "repo", path: "/repo" }] as never,
    allFolders: [{ id: 1, name: "repo", path: "/repo" }] as never,
  })
  window.history.replaceState(null, "", "/mobile?tab=me")
})
afterEach(() => {
  __setTabStoreLocalModeForTests(false)
})

describe("MobileRouteBridge", () => {
  it("keeps the route on what the address shows", () => {
    renderBridge()
    expect(route().routeId).toBe("away")
    go("?tab=assistant")
    expect(route().routeId).toBe("personalAgent")
    go("?tab=tasks")
    expect(route().routeId).toBe("tasks")
    go("?tab=tasks&v=conv&id=5")
    expect(route().routeId).toBe("conversations")
    go("?tab=me&v=page&route=forge")
    expect(route().routeId).toBe("forge")
    expect(search()).toBe("?tab=me&v=page&route=forge")
  })

  it("pushes a page a component opens, and goes to the tabs for theirs", () => {
    renderBridge()
    act(() => route().setRoute("tokenUsage"))
    expect(search()).toBe("?tab=me&v=page&route=tokenUsage")
    act(() => route().setRoute("tasks"))
    expect(search()).toBe("?tab=tasks")
    act(() => route().setRoute("personalAgent"))
    expect(search()).toBe("?tab=assistant")
  })

  it("pushes an extension's page with its key", () => {
    renderBridge()
    act(() => {
      useExtensionsStore.getState().openPage("ext:board")
      route().setRoute("extension")
    })
    expect(search()).toBe("?tab=me&v=page&route=extension&ext=ext%3Aboard")
  })

  it("opens the conversation a component brings forward", async () => {
    renderBridge()
    act(() => {
      route().openConversations()
      openConversation(5)
    })
    await flush()
    expect(search()).toBe("?tab=me&v=conv&id=5")
    // Brought forward again while on screen: nothing more.
    act(() => openConversation(5))
    await flush()
    expect(search()).toBe("?tab=me&v=conv&id=5")
  })

  it("opens the active conversation again from a page", async () => {
    act(() => openConversation(5))
    renderBridge()
    go("?tab=me&v=page&route=automations")
    act(() => {
      route().openConversations()
      openConversation(5)
    })
    await flush()
    expect(search()).toBe("?tab=me&v=conv&id=5")
  })

  it("opens nothing for the conversations asked for alone", async () => {
    act(() => openConversation(5))
    renderBridge()
    go("?tab=me&v=page&route=canvas")
    act(() => route().openConversations())
    await flush()
    expect(search()).toBe("?tab=me&v=page&route=canvas")
    expect(route().routeId).toBe("canvas")
  })

  it("does not follow the tab that closing the shown one brings forward", async () => {
    act(() => {
      openConversation(5)
      openConversation(6)
    })
    renderBridge()
    go("?tab=me&v=conv&id=6")
    act(() => useTabStore.getState().closeTab(tabIdOf(6)))
    await flush()
    expect(search()).toBe("?tab=me&v=conv&id=6")
    // Once back (as its screen goes on a delete), the next one asked for is
    // followed.
    go("?tab=me")
    act(() => openConversation(5))
    await flush()
    expect(search()).toBe("?tab=me&v=conv&id=5")
  })

  it("leaves a conversation replaced by a new session to the host", async () => {
    act(() => openConversation(5))
    renderBridge()
    go("?tab=me&v=conv&id=5")
    act(() => {
      const st = useTabStore.getState()
      st.openNewConversationTab(1, "/repo", { inheritFromActive: true })
      st.closeTab(tabIdOf(5))
    })
    await flush()
    expect(search()).toBe("?tab=me&v=conv&id=5")
  })
})
