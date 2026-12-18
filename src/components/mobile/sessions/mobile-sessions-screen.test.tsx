import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import type { SidebarConversationListProps } from "@/components/conversations/sidebar-conversation-list"

const h = vi.hoisted(() => ({
  props: null as SidebarConversationListProps | null,
  activeFolder: null as { id: number; path: string } | null,
}))
vi.mock("@/components/conversations/sidebar-conversation-list", () => ({
  SidebarConversationList: (props: SidebarConversationListProps) => {
    h.props = props
    return <div data-testid="list" />
  },
}))
vi.mock("@/contexts/active-folder-context", () => ({
  useActiveFolder: () => ({ activeFolder: h.activeFolder }),
}))

import enMessages from "@/i18n/messages/en.json"

import { MobileNavigatorProvider } from "../mobile-navigator"
import { MobileSessionsScreen } from "./mobile-sessions-screen"

function renderScreen() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileNavigatorProvider>
        <MobileSessionsScreen />
      </MobileNavigatorProvider>
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  h.props = null
  h.activeFolder = null
  localStorage.clear()
  window.history.replaceState(null, "", "/mobile?tab=sessions")
})

describe("MobileSessionsScreen", () => {
  it("pushes a conversation the list opens instead of opening a tab", () => {
    renderScreen()
    act(() =>
      h.props!.onOpenConversation!({ id: 12, agentType: "codex", folderId: 3 })
    )
    expect(window.location.search).toBe("?tab=sessions&v=conv&id=12")
  })

  it("pushes a draft for the list's new conversation and new chat", () => {
    renderScreen()
    act(() => h.props!.onNewConversation!({ folderId: 3 }))
    expect(window.location.search).toBe("?tab=sessions&v=new&folderId=3")
    act(() => h.props!.onNewConversation!({ folderId: null }))
    expect(window.location.search).toBe("?tab=sessions&v=new&chat=1")
  })

  it("starts a conversation in the active folder from the header", () => {
    h.activeFolder = { id: 4, path: "/four" }
    renderScreen()
    fireEvent.click(
      screen.getByRole("button", {
        name: enMessages.Mobile.conversation.newConversation,
      })
    )
    expect(window.location.search).toBe("?tab=sessions&v=new&folderId=4")
  })
})
