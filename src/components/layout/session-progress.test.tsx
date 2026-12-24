import { fireEvent, render, screen, within } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"
import enMessages from "@/i18n/messages/en.json"

const digestState = vi.hoisted(() => ({
  digest: {
    revision: 1,
    updatedAt: "2026-11-24T08:00:00Z",
    now: ["Migrating the server"],
    news: [],
    needsYou: [
      {
        id: "q",
        question: "Pick a schema",
        options: ["A", "B"],
        recommended: "A",
      },
    ],
    suggestions: [],
    answers: {},
    dismissedSuggestions: [],
  },
  brief: { text: "**Own the server migration.**", updatedAt: null },
}))
const actions = vi.hoisted(() => ({
  answer: vi.fn(async () => {}),
  dismiss: vi.fn(async () => {}),
}))
vi.mock("@/hooks/use-session-digest", () => ({
  useSessionDigest: () => ({
    digest: digestState.digest,
    refresh: async () => {},
  }),
  useDigestActions: () => ({
    answer: actions.answer,
    dismiss: actions.dismiss,
    canAnswer: true,
  }),
  useSessionBrief: () => digestState.brief,
}))

import { SessionProgress } from "./session-progress"

function show() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <SessionProgress conversationId={5} />
    </NextIntlClientProvider>
  )
}

describe("SessionProgress", () => {
  it("shows the digest with clickable answers and the brief under one header", () => {
    show()
    expect(
      screen.getByRole("heading", { name: "Session progress" })
    ).toBeInTheDocument()
    expect(screen.getByText("Migrating the server")).toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: /^A/ }))
    expect(actions.answer).toHaveBeenCalledWith("q", "A")
    expect(
      screen.getByText("Own the server migration.", {
        selector: '[data-streamdown="strong"]',
      })
    ).toBeInTheDocument()
  })

  it("collapses and expands the takeover notes", () => {
    const { container } = show()
    const details = container.querySelector("details") as HTMLElement
    const summary = within(details).getByText("Takeover notes")
    expect(details).not.toHaveAttribute("open")
    fireEvent.click(summary)
    expect(details).toHaveAttribute("open")
    fireEvent.click(summary)
    expect(details).not.toHaveAttribute("open")
  })

  it("hides the brief block when nothing was written", () => {
    digestState.brief = { text: "", updatedAt: null }
    show()
    expect(screen.queryByText("Takeover notes")).not.toBeInTheDocument()
    digestState.brief = {
      text: "**Own the server migration.**",
      updatedAt: null,
    }
  })
})
