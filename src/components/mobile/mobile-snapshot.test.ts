import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type {
  DbConversationSummary,
  FolderDetail,
  InboxSummary,
} from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  __resetInboxStoreForTests,
  applyInboxSummary,
  markInboxStale,
  useInboxStore,
} from "@/stores/inbox-store"

import { followMobileSnapshot, restoreMobileSnapshot } from "./mobile-snapshot"

const KEY = "codeg:mobile-snapshot"
const w = window as unknown as Record<string, unknown>

function conversation(id: number, over: object = {}): DbConversationSummary {
  return {
    id,
    parent_id: null,
    kind: "regular",
    pinned_at: null,
    updated_at: new Date(Date.UTC(2026, 0, 1) + id * 60_000).toISOString(),
    ...over,
  } as unknown as DbConversationSummary
}
const folder = { id: 1, name: "codeg" } as unknown as FolderDetail
const inbox = (...ids: number[]) =>
  ({
    items: ids.map((id) => ({ conversation_id: id })),
    counts: {},
  }) as unknown as InboxSummary

const empty = {
  conversations: [],
  conversationsHydrated: false,
  conversationsError: null,
  folders: [],
  allFolders: [],
  foldersHydrated: false,
}

/** The lists as the computer answered them. */
function loaded(conversations: DbConversationSummary[]) {
  useAppWorkspaceStore.setState({
    conversations,
    conversationsHydrated: true,
    folders: [folder],
    allFolders: [folder],
    foldersHydrated: true,
  })
}

let stop = () => {}

beforeEach(() => {
  vi.useFakeTimers()
  localStorage.clear()
  useAppWorkspaceStore.setState(empty)
  __resetInboxStoreForTests()
  w.__CODEG_MOBILE__ = { shell: 1, platform: "ios", version: "2.0.0" }
})
afterEach(() => {
  stop()
  stop = () => {}
  delete w.__CODEG_MOBILE__
  vi.useRealTimers()
})

describe("the kept conversation list", () => {
  it("is what the next opening shows, until the computer answers", () => {
    stop = followMobileSnapshot()
    loaded([conversation(1), conversation(2)])
    applyInboxSummary(inbox(2))
    vi.advanceTimersByTime(1_500)

    // The app is opened again.
    useAppWorkspaceStore.setState(empty)
    __resetInboxStoreForTests()
    restoreMobileSnapshot()
    const state = useAppWorkspaceStore.getState()
    expect(state.conversations.map((c) => c.id)).toEqual([1, 2])
    expect(state.allFolders).toEqual([folder])
    // Kept, not loaded: what fetches still does.
    expect(state.conversationsHydrated).toBe(false)
    expect(state.foldersHydrated).toBe(false)
    expect(useInboxStore.getState().live).toBe(false)
    expect(useInboxStore.getState().summary).toEqual(inbox(2))
  })

  it("keeps the latest, with the pinned and the inbox's whatever their age", () => {
    stop = followMobileSnapshot()
    loaded([
      conversation(1),
      conversation(2, { pinned_at: "2026-01-01T00:00:00Z" }),
      conversation(3),
      ...Array.from({ length: 80 }, (_, i) => conversation(100 + i)),
      conversation(900, { parent_id: 100 }),
    ])
    applyInboxSummary(inbox(3))
    vi.advanceTimersByTime(1_500)
    const kept = JSON.parse(localStorage.getItem(KEY)!).conversations.map(
      (c: { id: number }) => c.id
    )
    expect(kept).toHaveLength(62)
    expect(kept).toEqual(expect.arrayContaining([2, 3, 179, 120]))
    expect(kept).not.toContain(1)
    expect(kept).not.toContain(900)
  })

  it("is not written from a list the computer has not confirmed", () => {
    stop = followMobileSnapshot()
    applyInboxSummary(inbox())
    vi.advanceTimersByTime(1_500)
    expect(localStorage.getItem(KEY)).toBeNull()
    markInboxStale()
    loaded([conversation(1)])
    vi.advanceTimersByTime(1_500)
    expect(localStorage.getItem(KEY)).toBeNull()
  })

  it("is written at once when the app goes to the background", () => {
    stop = followMobileSnapshot()
    loaded([conversation(1)])
    applyInboxSummary(inbox())
    window.dispatchEvent(new Event("pagehide"))
    expect(localStorage.getItem(KEY)).not.toBeNull()
  })

  it("leaves out what it cannot read", () => {
    for (const raw of ["{", "null", '{"version":0}', '{"version":1}']) {
      localStorage.setItem(KEY, raw)
      restoreMobileSnapshot()
      expect(useAppWorkspaceStore.getState().conversations).toEqual([])
    }
  })

  it("is the mobile app's only", () => {
    delete w.__CODEG_MOBILE__
    stop = followMobileSnapshot()
    loaded([conversation(1)])
    applyInboxSummary(inbox())
    vi.advanceTimersByTime(1_500)
    expect(localStorage.getItem(KEY)).toBeNull()
  })
})
