import { beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  getInboxSummary: vi.fn(),
  markConversationRead: vi.fn(),
}))
vi.mock("@/lib/api", () => ({
  getInboxSummary: h.getInboxSummary,
  markConversationRead: h.markConversationRead,
}))

import type { InboxItem, InboxSummary } from "@/lib/types"

import {
  __resetInboxStoreForTests,
  applyInboxSummary,
  forgetInboxItem,
  inboxCountsOf,
  markInboxItemRead,
  markInboxStale,
  refreshInbox,
  restoreInboxSummary,
  useInboxStore,
} from "./inbox-store"

function item(id: number, patch: Partial<InboxItem> = {}): InboxItem {
  return {
    conversation_id: id,
    folder_id: 1,
    agent_type: "codex",
    kind: "regular",
    title: `c${id}`,
    bucket: "done",
    blocking: null,
    running_since: null,
    pending_count: 0,
    child_count: 0,
    unread: true,
    last_error: null,
    turn_ended_at: 1000 + id,
    updated_at: "2026-12-16T00:00:00Z",
    ...patch,
  }
}

function summary(items: InboxItem[]): InboxSummary {
  return { items, counts: inboxCountsOf(items) }
}

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (err: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

beforeEach(() => {
  __resetInboxStoreForTests()
  h.getInboxSummary.mockReset()
  h.markConversationRead.mockReset()
  vi.spyOn(console, "warn").mockImplementation(() => {})
})

describe("inbox store", () => {
  it("counts the badge as what needs you plus what was cancelled", () => {
    expect(
      inboxCountsOf([
        item(1, { bucket: "needs_you" }),
        item(2, { bucket: "running" }),
        item(3, { bucket: "cancelled" }),
        item(4, { bucket: "done" }),
        item(5, { bucket: "done" }),
      ])
    ).toEqual({ needs_you: 1, running: 1, cancelled: 1, done: 2, badge: 2 })
  })

  it("keeps a publication that arrived while a fetch was in flight", async () => {
    const fetch = deferred<InboxSummary>()
    h.getInboxSummary.mockReturnValueOnce(fetch.promise)
    const refreshing = refreshInbox()
    const live = summary([item(2)])
    applyInboxSummary(live)
    fetch.resolve(summary([item(1)]))
    await refreshing
    expect(useInboxStore.getState().summary).toBe(live)
  })

  it("takes a fetch nothing overtook, and says when the first one failed", async () => {
    h.getInboxSummary.mockRejectedValueOnce(new Error("down"))
    await refreshInbox()
    expect(useInboxStore.getState()).toMatchObject({
      summary: null,
      failed: true,
    })
    const fetched = summary([item(1)])
    h.getInboxSummary.mockResolvedValueOnce(fetched)
    await refreshInbox()
    expect(useInboxStore.getState()).toEqual({
      summary: fetched,
      failed: false,
      live: true,
    })
  })

  it("shows a kept inbox, and one from before a drop, as not live", async () => {
    restoreInboxSummary(summary([item(1)]))
    expect(useInboxStore.getState().live).toBe(false)
    const fetched = summary([item(2)])
    h.getInboxSummary.mockResolvedValueOnce(fetched)
    await refreshInbox()
    expect(useInboxStore.getState()).toMatchObject({
      summary: fetched,
      live: true,
    })
    // A kept one never takes the place of the computer's.
    restoreInboxSummary(summary([item(1)]))
    expect(useInboxStore.getState().summary).toBe(fetched)
    markInboxStale()
    expect(useInboxStore.getState()).toMatchObject({
      summary: fetched,
      live: false,
    })
    applyInboxSummary(fetched)
    expect(useInboxStore.getState().live).toBe(true)
  })

  it("drops a row marked read at once and tells the backend which turn was seen", async () => {
    applyInboxSummary(summary([item(1), item(2, { bucket: "cancelled" })]))
    h.markConversationRead.mockResolvedValueOnce(undefined)
    await markInboxItemRead(item(2, { bucket: "cancelled" }))
    expect(h.markConversationRead).toHaveBeenCalledWith(2, 1002)
    const state = useInboxStore.getState().summary
    expect(state?.items.map((i) => i.conversation_id)).toEqual([1])
    expect(state?.counts.badge).toBe(0)
  })

  it("puts the row back from the backend when marking it read fails", async () => {
    applyInboxSummary(summary([item(1)]))
    h.markConversationRead.mockRejectedValueOnce(new Error("nope"))
    h.getInboxSummary.mockResolvedValueOnce(summary([item(1)]))
    await expect(markInboxItemRead(item(1))).rejects.toThrow("nope")
    expect(
      useInboxStore.getState().summary?.items.map((i) => i.conversation_id)
    ).toEqual([1])
  })

  it("takes one off the backend's counts, not the capped list's", () => {
    applyInboxSummary({
      items: [item(1, { bucket: "cancelled" }), item(2)],
      counts: { needs_you: 1, running: 0, cancelled: 70, done: 60, badge: 71 },
    })
    forgetInboxItem(1)
    expect(useInboxStore.getState().summary?.counts).toEqual({
      needs_you: 1,
      running: 0,
      cancelled: 69,
      done: 60,
      badge: 70,
    })
  })

  it("forgets a deleted row", () => {
    applyInboxSummary(summary([item(1), item(2)]))
    forgetInboxItem(1)
    expect(
      useInboxStore.getState().summary?.items.map((i) => i.conversation_id)
    ).toEqual([2])
  })
})
