import { act, render } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/api", () => ({
  markConversationRead: vi.fn(async () => {}),
}))

import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"
import { markConversationRead } from "@/lib/api"
import type { DbConversationSummary } from "@/lib/types"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"

import {
  ConversationReadMarker,
  __resetReportedReadsForTests,
} from "./conversation-read-marker"

const mark = vi.mocked(markConversationRead)

function seed(read: Partial<DbConversationSummary>) {
  useAppWorkspaceStore.setState({
    conversations: [
      {
        id: 1,
        folder_id: 1,
        title: null,
        title_locked: false,
        agent_type: "codex",
        status: "pending_review",
        kind: "regular",
        model: null,
        git_branch: null,
        external_id: null,
        message_count: 1,
        child_count: 0,
        created_at: "2026-01-01T00:00:00.000Z",
        updated_at: "2026-01-01T00:00:00.000Z",
        pinned_at: null,
        ...read,
      },
    ],
  })
}

let focused = true
beforeEach(() => {
  resetAppWorkspaceStore()
  __resetReportedReadsForTests()
  mark.mockClear()
  focused = true
  vi.spyOn(document, "hasFocus").mockImplementation(() => focused)
})
afterEach(() => {
  vi.restoreAllMocks()
})

describe("ConversationReadMarker", () => {
  it("reports the turn on screen once", () => {
    seed({ turn_ended_at: 10, read_through_at: null })
    const { unmount } = render(<ConversationReadMarker conversationId={1} />)
    expect(mark).toHaveBeenCalledExactlyOnceWith(1, 10)
    unmount()
    render(<ConversationReadMarker conversationId={1} />)
    expect(mark).toHaveBeenCalledTimes(1)
  })

  it("reports nothing before any turn ended, or once read that far", () => {
    seed({ turn_ended_at: null, read_through_at: null })
    const { rerender } = render(<ConversationReadMarker conversationId={1} />)
    act(() => seed({ turn_ended_at: 10, read_through_at: 10 }))
    rerender(<ConversationReadMarker conversationId={1} />)
    expect(mark).not.toHaveBeenCalled()
  })

  it("reports a turn that ends while it is seen", () => {
    seed({ turn_ended_at: 10, read_through_at: 10 })
    render(<ConversationReadMarker conversationId={1} />)
    act(() => seed({ turn_ended_at: 20, read_through_at: 10 }))
    expect(mark).toHaveBeenCalledExactlyOnceWith(1, 20)
  })

  it("waits for the window's focus", () => {
    focused = false
    seed({ turn_ended_at: 10, read_through_at: null })
    render(<ConversationReadMarker conversationId={1} />)
    expect(mark).not.toHaveBeenCalled()
    focused = true
    act(() => {
      window.dispatchEvent(new Event("focus"))
    })
    expect(mark).toHaveBeenCalledExactlyOnceWith(1, 10)
  })

  it("leaves a turn that ends after the window lost focus unread", () => {
    seed({ turn_ended_at: 10, read_through_at: 10 })
    render(<ConversationReadMarker conversationId={1} />)
    focused = false
    act(() => {
      window.dispatchEvent(new Event("blur"))
    })
    act(() => seed({ turn_ended_at: 20, read_through_at: 10 }))
    expect(mark).not.toHaveBeenCalled()
  })

  it("reports nothing while covered", () => {
    seed({ turn_ended_at: 10, read_through_at: null })
    render(
      <OverlayHostHiddenProvider hidden>
        <ConversationReadMarker conversationId={1} />
      </OverlayHostHiddenProvider>
    )
    expect(mark).not.toHaveBeenCalled()
  })

  it("tries again after a failed report", async () => {
    mark.mockRejectedValueOnce(new Error("offline"))
    vi.spyOn(console, "error").mockImplementation(() => {})
    seed({ turn_ended_at: 10, read_through_at: null })
    const { unmount } = render(<ConversationReadMarker conversationId={1} />)
    await act(async () => {})
    unmount()
    render(<ConversationReadMarker conversationId={1} />)
    expect(mark).toHaveBeenCalledTimes(2)
  })
})
