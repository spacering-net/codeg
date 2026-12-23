import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"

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

function renderRow(selected?: boolean) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ul>
        <MobileConversationRow row={row} onOpen={vi.fn()} selected={selected} />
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

  it("is not marked otherwise", () => {
    renderRow()
    expect(
      screen
        .getByRole("button", { name: /Fix the build/ })
        .getAttribute("aria-current")
    ).toBeNull()
  })
})
