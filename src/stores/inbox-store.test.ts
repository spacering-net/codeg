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
  markInboxStale,
  markTurnsRead,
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
    expect(useInboxStore.getState()).toMatchObject({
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
    await markTurnsRead([{ id: 2, turnEndedAt: 1002 }])
    expect(h.markConversationRead).toHaveBeenCalledWith(2, 1002)
    const state = useInboxStore.getState().summary
    expect(state?.items.map((i) => i.conversation_id)).toEqual([1])
    expect(state?.counts.badge).toBe(0)
  })

  it("puts the row back from the backend when marking it read fails", async () => {
    applyInboxSummary(summary([item(1)]))
    h.markConversationRead.mockRejectedValueOnce(new Error("nope"))
    h.getInboxSummary.mockResolvedValueOnce(summary([item(1)]))
    await expect(markTurnsRead([{ id: 1, turnEndedAt: 1001 }])).rejects.toThrow(
      "nope"
    )
    expect(
      useInboxStore.getState().summary?.items.map((i) => i.conversation_id)
    ).toEqual([1])
  })

  it("keeps the turns marked read out of an inbox that still lists them", async () => {
    const needs = item(9, { bucket: "needs_you" })
    const all = [needs, item(1, { bucket: "cancelled" }), item(2), item(3)]
    applyInboxSummary(summary(all))
    const marks = [deferred<void>(), deferred<void>()]
    marks.forEach((m) => h.markConversationRead.mockReturnValueOnce(m.promise))
    const marking = markTurnsRead([
      { id: 1, turnEndedAt: 1001 },
      { id: 2, turnEndedAt: 1002 },
    ])
    const ids = () =>
      useInboxStore.getState().summary?.items.map((i) => i.conversation_id)
    expect(ids()).toEqual([9, 3])
    // Published with only the first of them written.
    marks[0].resolve()
    applyInboxSummary(summary([needs, item(2), item(3)]))
    expect(ids()).toEqual([9, 3])
    expect(useInboxStore.getState().summary?.counts).toEqual(
      inboxCountsOf([needs, item(3)])
    )
    marks[1].resolve()
    await marking
    // Built before the marks, fetched after them.
    h.getInboxSummary.mockResolvedValueOnce(summary(all))
    await refreshInbox()
    expect(ids()).toEqual([9, 3])
    // A later turn of one of them is listed; so is one that waits.
    applyInboxSummary(
      summary([
        item(1, { bucket: "needs_you" }),
        item(2, { turn_ended_at: 5000 }),
      ])
    )
    expect(ids()).toEqual([1, 2])
  })

  it("puts back only the refused ones, with one fetch", async () => {
    applyInboxSummary(summary([item(1), item(2), item(3)]))
    h.markConversationRead
      .mockResolvedValueOnce(undefined)
      .mockRejectedValueOnce(new Error("nope"))
      .mockRejectedValueOnce(new Error("nope"))
    h.getInboxSummary.mockResolvedValue(summary([item(1), item(2), item(3)]))
    await expect(
      markTurnsRead([1, 2, 3].map((id) => ({ id, turnEndedAt: 1000 + id })))
    ).rejects.toThrow("nope")
    expect(h.getInboxSummary).toHaveBeenCalledTimes(1)
    expect(
      useInboxStore.getState().summary?.items.map((i) => i.conversation_id)
    ).toEqual([2, 3])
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
