import { act, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import { markInboxStale, useInboxStore } from "@/stores/inbox-store"

import {
  MobileConversationRow,
  type ConversationRowData,
} from "./conversation-row"

const row: ConversationRowData = {
  id: 5,
  folderId: 1,
  agentType: "codex",
  title: "Fix the build",
  isChat: true,
  branch: null,
  state: { kind: "idle" },
  unread: false,
  at: null,
  turnEndedAt: null,
  pinned: false,
  completed: false,
}

function renderRow(selected?: boolean, data = row, waitsUntil?: string) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ul>
        <MobileConversationRow
          row={data}
          onOpen={vi.fn()}
          selected={selected}
          waitsUntil={waitsUntil}
        />
      </ul>
    </NextIntlClientProvider>
  )
}

describe("MobileConversationRow", () => {
  it("is marked current while its conversation is open beside the list", () => {
    renderRow(true)
    expect(
      screen.getByRole("button", { name: /Fix the build/, current: "page" })
    ).toBeTruthy()
  })

  it("neither spins nor counts what ran before the connection dropped", () => {
    const now = Date.now()
    const running: ConversationRowData = {
      ...row,
      state: { kind: "running", since: now - 65_000 },
      at: now - 3 * 3_600_000,
    }
    const view = renderRow(false, running)
    expect(view.container.querySelector(".animate-spin")).not.toBeNull()
    const ticking = view.container.textContent
    act(() => markInboxStale())
    expect(view.container.querySelector(".animate-spin")).toBeNull()
    expect(view.container.textContent).not.toBe(ticking)
    act(() => useInboxStore.setState({ live: true }))
    expect(view.container.textContent).toBe(ticking)
  })

  it("says that a stopped one goes on by itself, and when", () => {
    act(() => useInboxStore.setState({ live: true }))
    const now = Date.now()
    const running: ConversationRowData = {
      ...row,
      state: { kind: "running", since: now - 65_000 },
      unread: true,
      at: now,
    }
    const until = new Date(now + 2 * 3_600_000).toISOString()
    const view = renderRow(false, running, until)
    expect(view.container.querySelector(".animate-spin")).toBeNull()
    expect(screen.getByText("Goes on by itself")).toBeInTheDocument()
    expect(view.container.textContent).toMatch(/\d:\d\d/)
  })

  it("says that sub-agents still work behind an ended turn", () => {
    act(() => useInboxStore.setState({ live: true }))
    const view = renderRow(false, {
      ...row,
      state: { kind: "background" },
      unread: true,
      at: Date.now(),
    })
    expect(view.container.querySelector(".animate-spin")).toBeNull()
    expect(screen.getByText("Background tasks")).toBeInTheDocument()
    // Unknown while the connection is down.
    act(() => markInboxStale())
    expect(screen.queryByText("Background tasks")).toBeNull()
  })

  it("says that one waits for what to go on with", () => {
    renderRow(false, {
      ...row,
      state: { kind: "needs", block: "source", since: null },
    })
    expect(screen.getByText("Choose")).toBeInTheDocument()
  })

  it("is not marked otherwise", () => {
    renderRow()
    expect(
      screen
        .getByRole("button", { name: /Fix the build/ })
        .getAttribute("aria-current")
    ).toBeNull()
  })
})
