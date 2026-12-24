import { type ReactElement } from "react"
import { cleanup, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, describe, expect, it } from "vitest"

import { CollapsibleUserMessage } from "./collapsible-user-message"
import enMessages from "@/i18n/messages/en.json"
import { mockClampLayout } from "@/test-layout"
import type { AdaptedContentPart } from "@/lib/adapters/ai-elements-adapter"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { resetFolderTabsStore } from "@/stores/folder-tabs-store"
import { resetTabStore, useTabStore } from "@/stores/tab-store"
import { findSessionMessageSource } from "./session-message-anchor"
import {
  mergeAdjacentSessionResults,
  type ThreadRenderItem,
} from "./message-list-view"

function renderWithIntl(ui: ReactElement) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {ui}
    </NextIntlClientProvider>
  )
}

const TEXT_PART: AdaptedContentPart[] = [{ type: "text", text: "hello world" }]

describe("inter-session messages", () => {
  const first = "9bb21579-3854-42d6-8f1e-40410a141227"
  const second = "f31ac2d5-27f4-4b39-9a01-2c8d5e7f4a10"
  const turn = "432cc712-0e53-4257-9536-1fe5fee8943d"

  it("merges only adjacent results from the same source within one minute", () => {
    const result = (
      id: string,
      source: number,
      seconds: number
    ): ThreadRenderItem => {
      const timestamp = new Date(seconds * 1000).toISOString()
      const text = `[Result from conversation ${source}; turn ${turn}; stop_reason end_turn]\n\n${id}`
      return {
        kind: "turn",
        key: id,
        group: {
          id,
          role: "user",
          parts: [{ type: "text", text }],
          resources: [],
          images: [],
        },
        phase: "persisted",
        isResponseComplete: true,
        showStats: false,
        isRoleTransition: false,
        previousUserIndex: null,
        previousUserGroup: null,
        isLastAssistantRun: false,
        isThreadTail: false,
        sourceTurns: [
          { id, role: "user", timestamp, blocks: [{ type: "text", text }] },
        ],
      }
    }
    const items = mergeAdjacentSessionResults([
      result("one", 42, 0),
      result("two", 42, 60),
      result("three", 42, 61),
      result("four", 43, 62),
      result("five", 42, 63),
    ])
    expect(items.map((item) => item.key)).toEqual([
      "one",
      "three",
      "four",
      "five",
    ])
    expect(items[0]).toMatchObject({
      sourceTurns: [{ id: "one" }, { id: "two" }],
    })
  })

  it("shows a directed reply's kind and status, with details behind Show more", () => {
    renderWithIntl(
      <CollapsibleUserMessage
        parts={[
          {
            type: "text",
            text: `[Codeg message from conversation 42; message ${first}]\n\n[Automatic reply from session 42; replying to ${second}]\n\n[Result from conversation 42; turn ${turn}; stop_reason rejected]\n\nanswer`,
          },
        ]}
      />
    )
    expect(screen.getByText("Direct reply")).toBeInTheDocument()
    expect(screen.getByRole("img", { name: "Failed" })).toHaveTextContent("✕")
    expect(screen.queryByText(new RegExp(first))).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: "Show more" }))
    expect(
      screen.getByText(new RegExp(`msg ${first} .* turn ${turn} .* rejected`))
    ).toBeInTheDocument()
  })

  it("groups repeated senders and expands batch items independently", () => {
    const item = (id: string, reason: string, content: string) => {
      const body = `[Result from conversation 42; turn ${turn}; stop_reason ${reason}]\n\n${content}`
      return `[Codeg message from conversation 42; message ${id}; bytes ${new TextEncoder().encode(body).length}]\n\n${body}`
    }
    const text =
      `[Codeg delegation results; count 2; messages ${first}, ${second}]\n\n` +
      [
        item(first, "end_turn", "文字"),
        item(second, "cancelled", "other"),
      ].join("\n\n---\n\n")
    renderWithIntl(
      <CollapsibleUserMessage
        timestamp="2026-01-01T12:34:56Z"
        parts={[{ type: "text", text }]}
      />
    )
    expect(
      screen.getByText("Received 2 delegation results")
    ).toBeInTheDocument()
    expect(screen.getByText("Delegation result ×2")).toBeInTheDocument()
    expect(screen.getByText("文字")).toHaveClass("line-clamp-2")
    expect(screen.getByRole("img", { name: "Interrupted" })).toHaveTextContent(
      "⚠"
    )
    expect(screen.queryByText(new RegExp(first))).not.toBeInTheDocument()
    fireEvent.click(screen.getAllByRole("button", { name: "Show more" })[0]!)
    expect(screen.getByText(new RegExp(first))).toBeInTheDocument()
    expect(screen.queryByText(new RegExp(second))).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: "Expand all" }))
    expect(screen.getByText(new RegExp(second))).toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: "Collapse all" }))
    expect(screen.queryByText(new RegExp(first))).not.toBeInTheDocument()
    expect(
      findSessionMessageSource(
        [
          { role: "user", parts: [{ type: "text", text }] },
          { role: "assistant", parts: [] },
        ],
        {
          kind: "reply",
          messageId: second,
        }
      )
    ).toBe(1)
  })
})

describe("CollapsibleUserMessage", () => {
  let restoreMetrics: (() => void) | null = null

  afterEach(() => {
    restoreMetrics?.()
    restoreMetrics = null
  })

  it("keeps both conversation tabs open when following a sender link", () => {
    const workspace = useAppWorkspaceStore.getState()
    resetTabStore()
    resetFolderTabsStore()
    workspace.applyConversationUpsert({
      id: 42,
      folder_id: 1,
      title: "Sender",
      title_locked: false,
      agent_type: "claude_code",
      status: "pending",
      kind: "regular",
      model: null,
      git_branch: null,
      external_id: null,
      message_count: 0,
      child_count: 0,
      created_at: "2026-01-01T00:00:00Z",
      updated_at: "2026-01-01T00:00:00Z",
      pinned_at: null,
    })
    try {
      useTabStore.getState().openTab(1, 41, "claude_code")
      renderWithIntl(
        <CollapsibleUserMessage
          parts={[
            {
              type: "text",
              text: "[Codeg message from conversation 42]\n\nhello",
            },
          ]}
        />
      )
      const link = screen.getByRole("button", {
        name: "From conversation: Sender",
      })
      expect(link).toHaveClass("truncate")
      fireEvent.click(link)
      fireEvent.click(link)
      const { rawTabs, activeTabId } = useTabStore.getState()
      expect(rawTabs.map((tab) => tab.conversationId)).toEqual([41, 42])
      expect(
        rawTabs.find((tab) => tab.id === activeTabId)?.conversationId
      ).toBe(42)
    } finally {
      cleanup()
      resetTabStore()
      resetFolderTabsStore()
      useAppWorkspaceStore.setState({ conversations: workspace.conversations })
    }
  })

  it("renders short content with no toggle", () => {
    renderWithIntl(<CollapsibleUserMessage parts={TEXT_PART} />)

    expect(screen.getByText("hello world")).toBeInTheDocument()
    expect(
      screen.queryByTestId("collapsible-user-message-toggle")
    ).not.toBeInTheDocument()
    expect(
      screen.getByTestId("collapsible-user-message-content")
    ).not.toHaveClass("collapsed-content-fade")
  })

  it("renders the session source and receipt time separately from the message", () => {
    const timestamp = "2026-01-01T12:34:56Z"
    renderWithIntl(
      <CollapsibleUserMessage
        timestamp={timestamp}
        parts={[
          {
            type: "text",
            text: "[Codeg message from conversation 42]\n\nhello",
          },
        ]}
      />
    )
    const source = screen.getByText("From conversation: #42")
    expect(source.parentElement?.querySelector("time")).toHaveAttribute(
      "datetime",
      timestamp
    )
    expect(screen.getByText("hello")).toBeInTheDocument()
    expect(screen.queryByText(/Codeg message from/)).not.toBeInTheDocument()
  })

  it("shows a Show more toggle when content overflows the collapsed height", () => {
    restoreMetrics = mockClampLayout(600, 240)

    renderWithIntl(<CollapsibleUserMessage parts={TEXT_PART} />)

    const content = screen.getByTestId("collapsible-user-message-content")
    const toggle = screen.getByTestId("collapsible-user-message-toggle")
    expect(toggle).toHaveAttribute("aria-expanded", "false")
    expect(toggle).toHaveTextContent("Show more")
    expect(toggle).toHaveAttribute("aria-controls", content.id)
    expect(content).toHaveClass("max-h-60", "collapsed-content-fade")
  })

  it("comes back with its toggle when it mounts again", () => {
    // The thread is virtualized: scrolled away and back, a message mounts
    // again, and drawing it without its toggle until it is measured would
    // change its height under the list.
    const parts: AdaptedContentPart[] = [{ type: "text", text: "a long ask" }]
    restoreMetrics = mockClampLayout(600, 240)
    const first = renderWithIntl(<CollapsibleUserMessage parts={parts} />)
    expect(screen.getByTestId("collapsible-user-message-toggle")).toBeTruthy()
    first.unmount()
    restoreMetrics()
    // No layout this time (the observer has not reported yet).
    restoreMetrics = null

    renderWithIntl(<CollapsibleUserMessage parts={parts} />)
    expect(screen.getByTestId("collapsible-user-message-toggle")).toBeTruthy()
    expect(screen.getByTestId("collapsible-user-message-content")).toHaveClass(
      "collapsed-content-fade"
    )
  })

  it("starts other content unmeasured", () => {
    renderWithIntl(
      <CollapsibleUserMessage parts={[{ type: "text", text: "another" }]} />
    )
    expect(
      screen.queryByTestId("collapsible-user-message-toggle")
    ).not.toBeInTheDocument()
  })

  it("expands to Show less on click and removes the clamp", () => {
    restoreMetrics = mockClampLayout(600, 240)

    renderWithIntl(<CollapsibleUserMessage parts={TEXT_PART} />)

    fireEvent.click(screen.getByTestId("collapsible-user-message-toggle"))

    const toggle = screen.getByTestId("collapsible-user-message-toggle")
    expect(toggle).toHaveAttribute("aria-expanded", "true")
    expect(toggle).toHaveTextContent("Show less")
    const content = screen.getByTestId("collapsible-user-message-content")
    expect(content).not.toHaveClass("max-h-60")
    expect(content).not.toHaveClass("collapsed-content-fade")

    // Clicking again re-collapses.
    fireEvent.click(toggle)
    expect(toggle).toHaveAttribute("aria-expanded", "false")
    expect(toggle).toHaveTextContent("Show more")
  })
})
