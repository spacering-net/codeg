import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import arMessages from "@/i18n/messages/ar.json"
import enMessages from "@/i18n/messages/en.json"
import type { ConversationSearchHit } from "@/lib/api/conversation-search"
import { SearchHitRow } from "./search-hit-row"
import { messageHit, titleHit } from "./test-fixtures"

vi.mock("@/components/agent-icon", () => ({ AgentIcon: () => null }))

const text = enMessages.ConversationSearch.list

function renderRow(
  hit: ConversationSearchHit,
  query = "",
  folderName: string | null = null
) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <SearchHitRow hit={hit} query={query} folderName={folderName} />
    </NextIntlClientProvider>
  )
}

const marks = (container: HTMLElement) =>
  Array.from(container.querySelectorAll("mark"), (mark) => mark.textContent)

describe("SearchHitRow", () => {
  beforeEach(() => {
    vi.useFakeTimers({ now: new Date("2026-12-04T10:00:00Z") })
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  it("marks the words in the title, and says where and when", () => {
    const { container } = renderRow(
      titleHit(1, { title: "Loader fails" }),
      "loader",
      "codeg"
    )
    expect(marks(container)).toEqual(["Loader"])
    expect(screen.getByText("codeg")).toBeInTheDocument()
    expect(screen.getByText("Codex")).toBeInTheDocument()
    // When the conversation last moved: nothing said in it is shown.
    expect(screen.getByText("2 days ago")).toBeInTheDocument()
    expect(container.querySelector("p")).toBeNull()
  })

  it.each([
    ["owner", text.owner],
    ["agent", text.agent],
    ["prompt", text.prompt],
  ] as const)("says whose words an excerpt is (%s)", (role, label) => {
    const { container } = renderRow(messageHit(1, { role }), "loader")
    expect(container.querySelector("p")?.textContent).toBe(
      `${label} …the loader of 1…`
    )
    expect(marks(container)).toEqual(["loader"])
    // When it was said.
    expect(screen.getByText("1 day ago")).toBeInTheDocument()
  })

  it("counts the places when there are more than one", () => {
    const { container, unmount } = renderRow({ ...messageHit(1), matches: 3 })
    expect(container.textContent).toContain("3 matches")
    unmount()
    renderRow(messageHit(1))
    expect(screen.queryByText(/match/)).toBeNull()
  })

  it("names a conversation that has no title, and marks nothing in it", () => {
    const { container } = renderRow(titleHit(1, { title: null }), "untitled")
    expect(
      screen.getByText(enMessages.Folder.search.untitledConversation)
    ).toBeInTheDocument()
    expect(marks(container)).toEqual([])
  })

  it("holds long text without a space within its own width", () => {
    const long = "x".repeat(4000)
    const { container } = renderRow(
      messageHit(1, { excerpt: long }, { title: long }),
      "",
      long
    )
    const [title, excerpt, folder] = screen.getAllByText(long)
    expect(title).toHaveClass("min-w-0", "truncate")
    expect(excerpt.closest("p")).toHaveClass("line-clamp-2", "wrap-anywhere")
    expect(folder).toHaveClass("min-w-0", "truncate")
    expect(container.firstElementChild).toHaveClass("min-w-0")
  })

  it("lets a text run its own way in an interface that runs the other", () => {
    const { container } = render(
      <NextIntlClientProvider locale="ar" messages={arMessages}>
        <SearchHitRow
          hit={messageHit(1, {}, { title: "Loader (fails)" })}
          query="loader"
          folderName="codeg"
        />
      </NextIntlClientProvider>
    )
    expect(container.querySelector("mark")?.parentElement).toHaveAttribute(
      "dir",
      "auto"
    )
    // The label is outside of what runs by itself.
    const excerpt = container.querySelector("p bdi")
    expect(excerpt?.textContent).toBe("…the loader of 1…")
  })
})
