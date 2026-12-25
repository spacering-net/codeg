import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"

const mocks = vi.hoisted(() => ({ getSessionTranscript: vi.fn() }))

vi.mock("@/lib/api/history-transcript", () => ({
  getConversationTranscript: vi.fn(),
  getSessionTranscript: mocks.getSessionTranscript,
}))

import enMessages from "@/i18n/messages/en.json"
import { SubagentSessionDialog } from "./subagent-session-dialog"

describe("SubagentSessionDialog", () => {
  it("shows a failed read's message, not [object Object]", async () => {
    // The transport rejects with the backend's error object, not an `Error`.
    mocks.getSessionTranscript.mockRejectedValue({
      code: "not_found",
      message: "Not found",
      detail: "conversation 019a1cf0 not found",
    })
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <SubagentSessionDialog
          open
          onOpenChange={() => {}}
          sessionId="019a1cf0-5aaa-7bbb-8ccc-0123456789ab"
          agentType="codex"
        />
      </NextIntlClientProvider>
    )
    expect(
      await screen.findByText("conversation 019a1cf0 not found")
    ).toBeInTheDocument()
    expect(screen.queryByText("[object Object]")).toBeNull()
  })
})
