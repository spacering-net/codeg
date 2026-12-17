import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider, type Locale } from "next-intl"
import { describe, expect, it, vi } from "vitest"
import type { Components } from "react-markdown"

const markdown = vi.hoisted(() => ({
  last: null as { components?: Components } | null,
}))
const openUrl = vi.hoisted(() => vi.fn(() => Promise.resolve()))

// The markdown pipeline is ESM-only and its rendering isn't what's under test
// here — what matters is WHICH half of the body reaches it, and which anchor
// the notes hand that pipeline.
vi.mock("react-markdown", () => ({
  default: (props: { children?: string; components?: Components }) => {
    markdown.last = props
    return <div data-testid="markdown">{props.children ?? null}</div>
  },
}))
vi.mock("remark-gfm", () => ({ default: () => undefined }))
vi.mock("@/lib/platform", () => ({ openUrl }))

import { ReleaseNotes } from "./release-notes"

const ENGLISH = "# Release version 0.24.0\n\nNotification sounds."
const CHINESE = "# 发布版本 0.24.0\n\n通知声音。"
const BILINGUAL = `${ENGLISH}\n\n-----------------------------\n\n${CHINESE}`

function renderNotes(locale: Locale, notes = BILINGUAL) {
  return render(
    <NextIntlClientProvider locale={locale} messages={{}}>
      <ReleaseNotes notes={notes} emptyLabel="No notes" />
    </NextIntlClientProvider>
  )
}

describe("ReleaseNotes", () => {
  it("renders the Chinese half for a Chinese interface", () => {
    for (const locale of ["zh-CN", "zh-TW"] as const) {
      const { unmount } = renderNotes(locale)
      expect(screen.getByTestId("markdown").textContent).toBe(CHINESE)
      unmount()
    }
  })

  it("renders the English half everywhere else", () => {
    for (const locale of ["en", "ja", "de"] as const) {
      const { unmount } = renderNotes(locale)
      expect(screen.getByTestId("markdown").textContent).toBe(ENGLISH)
      unmount()
    }
  })

  it("renders a body that isn't bilingual whole", () => {
    const body = "# Release version 0.24.0\n\nEnglish only."
    renderNotes("zh-CN", body)
    expect(screen.getByTestId("markdown").textContent).toBe(body)
  })

  it("falls back to the empty label when a release carries no notes", () => {
    renderNotes("en", "   ")
    expect(screen.queryByTestId("markdown")).toBeNull()
    expect(screen.getByText("No notes")).toBeTruthy()
  })

  it("opens a web link outside the app window", () => {
    const notes = renderNotes("en")
    const Anchor = markdown.last?.components?.a
    expect(Anchor).toBeTypeOf("function")
    notes.unmount()
    if (typeof Anchor !== "function") return
    render(<Anchor href="https://example.com/notes">notes</Anchor>)
    fireEvent.click(screen.getByRole("link", { name: "notes" }))
    expect(openUrl).toHaveBeenCalledWith("https://example.com/notes")
  })

  it("does not turn a non-web address into a navigable link", () => {
    const notes = renderNotes("en")
    const Anchor = markdown.last?.components?.a
    expect(Anchor).toBeTypeOf("function")
    notes.unmount()
    if (typeof Anchor !== "function") return
    const view = render(<Anchor href="/session">stay</Anchor>)
    expect(view.queryByRole("link")).toBeNull()
    expect(view.getByText("stay").tagName).toBe("SPAN")
  })
})
