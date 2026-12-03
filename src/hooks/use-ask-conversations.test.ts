import { createElement } from "react"
import { act, cleanup, render, waitFor, within } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { ConversationChange, DbConversationSummary } from "@/lib/types"

const mocks = vi.hoisted(() => {
  const listeners = new Set<(change: ConversationChange) => void>()
  const reconnectCallbacks = new Set<() => void>()
  return {
    listeners,
    reconnectCallbacks,
    listAskConversations:
      vi.fn<(parentId: number) => Promise<DbConversationSummary[]>>(),
    listCheckConversations:
      vi.fn<(parentId: number) => Promise<DbConversationSummary[]>>(),
    unlisten: vi.fn(),
    reconnectOff: vi.fn(),
  }
})

vi.mock("@/lib/api", () => ({
  listAskConversations: mocks.listAskConversations,
  listCheckConversations: mocks.listCheckConversations,
}))

vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn(
    async (_event: string, handler: (change: ConversationChange) => void) => {
      mocks.listeners.add(handler)
      return () => {
        mocks.listeners.delete(handler)
        mocks.unlisten()
      }
    }
  ),
  onTransportReconnect: vi.fn((callback: () => void) => {
    mocks.reconnectCallbacks.add(callback)
    return () => {
      mocks.reconnectCallbacks.delete(callback)
      mocks.reconnectOff()
    }
  }),
}))

import {
  applyAskConversationChange,
  resetLinkedConversationsCache,
  useAskConversations,
  useCheckConversations,
} from "./use-ask-conversations"

function ask(
  overrides: Partial<DbConversationSummary> & { id: number }
): DbConversationSummary {
  return {
    folder_id: 1,
    title: null,
    title_locked: false,
    agent_type: "claude_code",
    status: "in_progress",
    kind: "ask",
    model: null,
    git_branch: null,
    external_id: null,
    message_count: 0,
    child_count: 0,
    created_at: "2026-11-24T00:00:00.000Z",
    updated_at: "2026-11-24T00:00:00.000Z",
    pinned_at: null,
    parent_id: 7,
    ...overrides,
  }
}

describe("applyAskConversationChange", () => {
  const older = ask({ id: 1, created_at: "2026-11-24T00:00:00.000Z" })
  const newer = ask({ id: 2, created_at: "2026-11-24T01:00:00.000Z" })

  it("adds a new ask of this conversation newest first", () => {
    const rows = applyAskConversationChange([older], 7, {
      kind: "upsert",
      summary: newer,
    })
    expect(rows.map((row) => row.id)).toEqual([2, 1])
  })

  it("replaces a listed ask in place", () => {
    const renamed = { ...older, title: "renamed" }
    const rows = applyAskConversationChange([newer, older], 7, {
      kind: "upsert",
      summary: renamed,
    })
    expect(rows).toEqual([newer, renamed])
  })

  it("drops an ask that was unlinked into an ordinary conversation", () => {
    const rows = applyAskConversationChange([newer, older], 7, {
      kind: "upsert",
      summary: { ...older, kind: "regular", parent_id: undefined },
    })
    expect(rows.map((row) => row.id)).toEqual([2])
  })

  it("ignores conversations that aren't this one's asks", () => {
    const rows = [newer]
    expect(
      applyAskConversationChange(rows, 7, {
        kind: "upsert",
        summary: ask({ id: 9, parent_id: 8 }),
      })
    ).toBe(rows)
    // A delegation child of this conversation is not one of its asks.
    expect(
      applyAskConversationChange(rows, 7, {
        kind: "upsert",
        summary: ask({ id: 10, kind: "delegate" }),
      })
    ).toBe(rows)
    expect(
      applyAskConversationChange(rows, 7, { kind: "deleted", id: 9 })
    ).toBe(rows)
    expect(
      applyAskConversationChange(rows, 7, {
        kind: "status",
        id: 9,
        status: "completed",
      })
    ).toBe(rows)
  })

  it("drops a deleted ask and follows a status change", () => {
    expect(
      applyAskConversationChange([newer, older], 7, { kind: "deleted", id: 2 })
    ).toEqual([older])
    const rows = applyAskConversationChange([newer], 7, {
      kind: "status",
      id: 2,
      status: "completed",
    })
    expect(rows[0].status).toBe("completed")
  })

  it("keeps a check list apart from the asks", () => {
    const check = ask({ id: 11, kind: "check" })
    // Into the checks…
    expect(
      applyAskConversationChange(
        [],
        7,
        { kind: "upsert", summary: check },
        "check"
      ).map((row) => row.id)
    ).toEqual([11])
    // …not the asks, and an ask is not a check.
    const asks = [newer]
    expect(
      applyAskConversationChange(asks, 7, { kind: "upsert", summary: check })
    ).toBe(asks)
    const checks = [check]
    expect(
      applyAskConversationChange(
        checks,
        7,
        { kind: "upsert", summary: older },
        "check"
      )
    ).toBe(checks)
  })
})

function Probe({
  kind,
  parentId,
}: {
  kind: "ask" | "check"
  parentId: number | null
}) {
  const askRows = useAskConversations(kind === "ask" ? parentId : null)
  const checkRows = useCheckConversations(kind === "check" ? parentId : null)
  const rows = kind === "ask" ? askRows : checkRows
  return createElement(
    "span",
    { "data-testid": `probe-${kind}` },
    rows ? rows.map((row) => row.id).join(",") : "loading"
  )
}

function emitConversationChange(change: ConversationChange) {
  for (const listener of [...mocks.listeners]) {
    listener(change)
  }
}

describe("useAskConversations / useCheckConversations shared cache", () => {
  beforeEach(() => {
    resetLinkedConversationsCache()
    mocks.listeners.clear()
    mocks.reconnectCallbacks.clear()
    mocks.listAskConversations.mockReset()
    mocks.listCheckConversations.mockReset()
    mocks.unlisten.mockReset()
    mocks.reconnectOff.mockReset()
  })

  afterEach(() => {
    cleanup()
    resetLinkedConversationsCache()
  })

  it("deduplicates concurrent ask subscribers and broadcasts live updates", async () => {
    let resolveList!: (rows: DbConversationSummary[]) => void
    mocks.listAskConversations.mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveList = resolve
        })
    )

    const older = ask({ id: 1, created_at: "2026-11-24T00:00:00.000Z" })
    const newer = ask({ id: 2, created_at: "2026-11-24T01:00:00.000Z" })
    const added = ask({ id: 3, created_at: "2026-11-24T02:00:00.000Z" })

    const view = render(
      createElement(
        "div",
        null,
        createElement(Probe, { kind: "ask", parentId: 7 }),
        createElement(Probe, { kind: "ask", parentId: 7 })
      )
    )

    expect(mocks.listAskConversations).toHaveBeenCalledTimes(1)
    expect(mocks.listAskConversations).toHaveBeenCalledWith(7)

    await waitFor(() => {
      expect(mocks.listeners.size).toBe(1)
    })

    act(() => {
      resolveList([newer, older])
    })

    await waitFor(() => {
      const texts = view
        .getAllByTestId("probe-ask")
        .map((node) => node.textContent)
      expect(texts).toEqual(["2,1", "2,1"])
    })

    act(() => {
      emitConversationChange({ kind: "upsert", summary: added })
    })

    await waitFor(() => {
      const texts = view
        .getAllByTestId("probe-ask")
        .map((node) => node.textContent)
      expect(texts).toEqual(["3,2,1", "3,2,1"])
    })
  })

  it("isolates check cache entries from ask cache entries for the same parent", async () => {
    const askRow = ask({ id: 10, kind: "ask" })
    const checkRow = ask({ id: 20, kind: "check" })
    mocks.listAskConversations.mockResolvedValue([askRow])
    mocks.listCheckConversations.mockResolvedValue([checkRow])

    const view = render(
      createElement(
        "div",
        null,
        createElement(Probe, { kind: "ask", parentId: 7 }),
        createElement(Probe, { kind: "check", parentId: 7 })
      )
    )

    await waitFor(() => {
      expect(view.getByTestId("probe-ask").textContent).toBe("10")
      expect(view.getByTestId("probe-check").textContent).toBe("20")
    })
    expect(mocks.listAskConversations).toHaveBeenCalledTimes(1)
    expect(mocks.listCheckConversations).toHaveBeenCalledTimes(1)
  })

  it("tears down listeners and clears cache only after the last subscriber unmounts", async () => {
    const first = ask({ id: 1 })
    const second = ask({ id: 2 })
    mocks.listAskConversations
      .mockResolvedValueOnce([first])
      .mockResolvedValueOnce([second])

    const view1 = render(createElement(Probe, { kind: "ask", parentId: 7 }))
    const view2 = render(createElement(Probe, { kind: "ask", parentId: 7 }))

    await waitFor(() => {
      expect(within(view1.container).getByTestId("probe-ask").textContent).toBe(
        "1"
      )
      expect(within(view2.container).getByTestId("probe-ask").textContent).toBe(
        "1"
      )
      expect(mocks.listeners.size).toBe(1)
    })

    view1.unmount()
    expect(mocks.unlisten).not.toHaveBeenCalled()
    expect(mocks.reconnectOff).not.toHaveBeenCalled()
    expect(mocks.listeners.size).toBe(1)

    view2.unmount()
    await waitFor(() => {
      expect(mocks.unlisten).toHaveBeenCalledTimes(1)
      expect(mocks.reconnectOff).toHaveBeenCalledTimes(1)
      expect(mocks.listeners.size).toBe(0)
    })

    const view3 = render(createElement(Probe, { kind: "ask", parentId: 7 }))
    await waitFor(() => {
      expect(within(view3.container).getByTestId("probe-ask").textContent).toBe(
        "2"
      )
    })
    expect(mocks.listAskConversations).toHaveBeenCalledTimes(2)
  })
})
