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

function renderRow(selected?: boolean, data = row) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ul>
        <MobileConversationRow
          row={data}
          onOpen={vi.fn()}
          selected={selected}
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

  it("is not marked otherwise", () => {
    renderRow()
    expect(
      screen
        .getByRole("button", { name: /Fix the build/ })
        .getAttribute("aria-current")
    ).toBeNull()
  })
})
