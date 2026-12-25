/**
 * Coverage for the windowed conversation-loading protocol:
 * - cold loads request a tail window; refreshes re-request the loaded window
 *   (`fromIndex = turns_offset`) and fall back to a fresh tail when the
 *   prefix fingerprint no longer matches (compaction rewrote history);
 * - `loadOlderTurns` prepends an older page only when its seam proof matches
 *   the current window fingerprint, participates in the fetch-generation
 *   total order, and is single-flight;
 * - the watermark overlay retirement respects window coverage (an overlay
 *   whose persisted twin fell before the window start must never be retired
 *   into nothingness);
 * - `syncTurnMetadata` anchors at the captured batch boundary and refuses to
 *   patch when the boundary fingerprint mismatches (metadata absence is
 *   recoverable, a mis-patch is not).
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import type {
  ConversationTurnsPage,
  DbConversationDetail,
  MessageTurn,
} from "@/lib/types"
import { extendPrefixFingerprint, FNV_SEED_HEX } from "@/lib/turn-window"
import {
  resetConversationRuntimeStore,
  sessionHoldsOnlyLiveReply,
  useConversationRuntimeStore,
  TAIL_TURNS_DEFAULT,
  OLDER_TURNS_PAGE_SIZE,
  type ConversationRuntimeSession,
} from "@/stores/conversation-runtime-store"

vi.mock("@/lib/api", () => ({
  getFolderConversation: vi.fn(),
  getFolderConversationTurns: vi.fn(),
}))

const { getFolderConversation, getFolderConversationTurns } =
  await import("@/lib/api")
const mockGet = vi.mocked(getFolderConversation)
const mockGetTurns = vi.mocked(getFolderConversationTurns)

const CID = 77

function ts(secs: number): string {
  return new Date(1_700_000_000_000 + secs * 1000).toISOString()
}

function turn(
  id: string,
  role: MessageTurn["role"],
  secs: number
): MessageTurn {
  return {
    id,
    role,
    blocks: [{ type: "text", text: id }],
    timestamp: ts(secs),
  }
}

/** Full synthetic transcript: u0 a1 u2 a3 u4 a5 (global indices 0..5). */
const FULL: MessageTurn[] = [
  turn("turn-0", "user", 0),
  turn("turn-1", "assistant", 1),
  turn("turn-2", "user", 2),
  turn("turn-3", "assistant", 3),
  turn("turn-4", "user", 4),
  turn("turn-5", "assistant", 5),
]

function hashPrefix(count: number): string {
  const h = extendPrefixFingerprint(FNV_SEED_HEX, FULL.slice(0, count))
  if (h === null) throw new Error("fingerprint failed")
  return h
}

function windowedDetail(
  offset: number,
  overrides: Partial<DbConversationDetail> = {}
): DbConversationDetail {
  const turns = FULL.slice(offset)
  return {
    summary: {
      id: CID,
      folder_id: 1,
      agent_type: "claude_code",
      title: null,
      title_locked: false,
      status: "completed",
      kind: "regular",
      model: null,
      git_branch: null,
      external_id: "ext-1",
      message_count: FULL.length,
      child_count: 0,
      created_at: ts(0),
      updated_at: ts(10),
      pinned_at: null,
    },
    turns,
    session_stats: null,
    transcript_watermark: null,
    in_flight_user_turn_id: null,
    turns_offset: offset,
    turns_total: FULL.length,
    assistant_turns_before_offset: FULL.slice(0, offset).filter(
      (t) => t.role === "assistant"
    ).length,
    user_turns_before_offset: FULL.slice(0, offset).filter(
      (t) => t.role === "user"
    ).length,
    prefix_hash: hashPrefix(offset),
    uncovered_prefix_max_ts: offset > 0 ? FULL[offset - 1].timestamp : null,
    ...overrides,
  }
}

function page(
  start: number,
  end: number,
  overrides: Partial<ConversationTurnsPage> = {}
): ConversationTurnsPage {
  return {
    turns: FULL.slice(start, end),
    turns_offset: start,
    turns_total: FULL.length,
    assistant_turns_before_offset: FULL.slice(0, start).filter(
      (t) => t.role === "assistant"
    ).length,
    user_turns_before_offset: FULL.slice(0, start).filter(
      (t) => t.role === "user"
    ).length,
    prefix_hash: hashPrefix(start),
    prefix_hash_before_index: hashPrefix(end),
    uncovered_prefix_max_ts: start > 0 ? FULL[start - 1].timestamp : null,
    ...overrides,
  }
}

function emptySession(conversationId: number): ConversationRuntimeSession {
  return {
    conversationId,
    externalId: "ext-1",
    dbConversationId: null,
    detail: null,
    detailLoading: false,
    detailError: null,
    acpLoadError: null,
    localTurns: [],
    backgroundTurns: [],
    pendingBackgroundSettlements: [],
    pendingCancelledTurnReports: null,
    optimisticTurns: [],
    liveMessage: null,
    syncState: "idle",
    activeTurnToken: null,
    lastTurnOwned: false,
    liveOwnsActiveTurn: false,
    delegationKickoffText: null,
    sessionStats: null,
    historyAssistantBaseline: null,
    batchBoundaryIndex: null,
    batchBoundaryPrefixHash: null,
    loadingOlderTurns: false,
    olderTurnsPrependEpoch: 0,
    pendingOutOfTurnContent: false,
    pendingCleanup: false,
  }
}

function seed(overrides: Partial<ConversationRuntimeSession>): void {
  useConversationRuntimeStore.setState({
    byConversationId: new Map([[CID, { ...emptySession(CID), ...overrides }]]),
  })
}

function session(): ConversationRuntimeSession | undefined {
  return useConversationRuntimeStore.getState().byConversationId.get(CID)
}

function actions() {
  return useConversationRuntimeStore.getState().actions
}

async function flush(): Promise<void> {
  await Promise.resolve()
  await Promise.resolve()
  await Promise.resolve()
}

beforeEach(() => {
  resetConversationRuntimeStore()
  mockGet.mockReset()
  mockGetTurns.mockReset()
})

afterEach(() => {
  vi.useRealTimers()
})

describe("windowed fetch/refetch", () => {
  it.each(["caught up", "edit", "rewound", "new load"])(
    "checks a manual read that missed the completed send (%s)",
    async (mode) => {
      const history = windowedDetail(0, {
        turns: FULL.slice(0, 4),
        turns_total: 4,
      })
      seed({ detail: history })
      actions().appendOptimisticTurn(CID, turn("q", "user", 4), "q")
      // The first read parsed the history before the prompt was persisted.
      // The reply finishes before that read returns.
      let finish: (detail: DbConversationDetail) => void = () => {}
      const read =
        mode === "edit"
          ? {
              ...history,
              turns: [...FULL.slice(0, 3), turn("edit", "assistant", 3)],
            }
          : history
      mockGet.mockResolvedValueOnce(read).mockImplementationOnce(
        () =>
          new Promise<DbConversationDetail>((resolve) => {
            finish = resolve
          })
      )
      const load = actions().refetchDetail(CID, { manualReload: true })
      actions().completeTurn(CID, {
        id: "r",
        role: "assistant",
        content: [{ type: "text", text: "turn-5" }],
        startedAt: Date.parse(ts(5)),
      })
      await load
      expect(session()?.detailLoading).toBe(false)
      if (mode === "new load") {
        expect(mockGet).toHaveBeenCalledTimes(2)
        mockGet.mockResolvedValueOnce(history)
        await actions().refetchDetail(CID)
      }
      finish(
        mode === "rewound" || mode === "edit" ? history : windowedDetail(0)
      )
      await flush()
      expect(session()?.detail?.turns).toEqual(
        mode === "caught up" ? FULL : read.turns
      )
      expect(session()?.localTurns).toEqual([])
      expect(mockGet).toHaveBeenCalledTimes(mode === "new load" ? 3 : 2)
    }
  )
  it.each([true, false])(
    "checks the draft stream when the reload lands (finished: %s)",
    async (finished) => {
      const draft = -CID
      const getDraft = () =>
        useConversationRuntimeStore.getState().byConversationId.get(draft)
      actions().setDbConversationId(draft, CID)
      actions().removeConversation(draft)
      actions().setLiveMessage(
        draft,
        {
          id: "m",
          role: "assistant",
          content: [{ type: "text", text: "turn-5" }],
          startedAt: Date.parse(ts(5)),
        },
        true
      )
      expect(getDraft()?.syncState).toBe("idle")
      expect(getDraft()?.dbConversationId).toBeNull()
      actions().setDbConversationId(draft, CID)
      // The running prompt may not have reached storage yet.
      const detail = windowedDetail(
        0,
        finished
          ? {}
          : {
              turns: FULL.slice(0, 4),
              turns_total: 4,
            }
      )
      mockGet.mockResolvedValueOnce(detail)
      const load = actions().refetchDetail(draft, {
        preserveLive: () => sessionHoldsOnlyLiveReply(getDraft()),
      })
      expect(getDraft()?.detailLoading).toBe(true)
      expect(mockGet).toHaveBeenCalledWith(CID, {
        tailTurns: TAIL_TURNS_DEFAULT,
      })
      if (finished) actions().completeTurn(draft)
      await load
      expect(session()).toBeUndefined()
      expect(getDraft()?.detail).toBe(detail)
      expect(getDraft()?.localTurns).toHaveLength(0)
      expect(getDraft()?.liveMessage?.id).toBe(finished ? undefined : "m")
    }
  )

  it("keeps only a reply with nothing sent from the view", () => {
    const draft = -CID
    const getDraft = () =>
      useConversationRuntimeStore.getState().byConversationId.get(draft)
    expect(sessionHoldsOnlyLiveReply(getDraft())).toBe(false)
    actions().setLiveMessage(
      draft,
      {
        id: "m",
        role: "assistant",
        content: [{ type: "text", text: "turn-5" }],
        startedAt: Date.parse(ts(5)),
      },
      true
    )
    expect(sessionHoldsOnlyLiveReply(getDraft())).toBe(true)
    // A turn sent from this view: the settled load owns its replacement.
    actions().completeTurn(draft)
    expect(getDraft()?.localTurns.length).toBeGreaterThan(0)
    expect(sessionHoldsOnlyLiveReply(getDraft())).toBe(false)
  })

  it("cold fetch requests the default tail window", async () => {
    seed({})
    mockGet.mockResolvedValue(windowedDetail(4))
    actions().fetchDetail(CID)
    await flush()
    expect(mockGet).toHaveBeenCalledWith(CID, { tailTurns: TAIL_TURNS_DEFAULT })
    expect(session()?.detail?.turns_offset).toBe(4)
  })

  it("refetch on a windowed detail refreshes the loaded window in place", async () => {
    seed({ detail: windowedDetail(2) })
    mockGet.mockResolvedValue(windowedDetail(2))
    actions().refetchDetail(CID)
    await flush()
    expect(mockGet).toHaveBeenCalledTimes(1)
    expect(mockGet).toHaveBeenCalledWith(CID, { fromIndex: 2 })
    expect(session()?.detail?.turns.map((t) => t.id)).toEqual([
      "turn-2",
      "turn-3",
      "turn-4",
      "turn-5",
    ])
  })

  it("refetch falls back to a fresh tail when the prefix fingerprint changed", async () => {
    seed({ detail: windowedDetail(2) })
    // The window-refresh read reports a REWRITTEN prefix (different hash);
    // the loaded window's coordinates are garbage → a second request must
    // reload a fresh tail and commit that instead.
    mockGet
      .mockResolvedValueOnce(
        windowedDetail(2, { prefix_hash: "00000000000000ff" })
      )
      .mockResolvedValueOnce(windowedDetail(4))
    actions().refetchDetail(CID)
    await flush()
    expect(mockGet).toHaveBeenNthCalledWith(1, CID, { fromIndex: 2 })
    expect(mockGet).toHaveBeenNthCalledWith(2, CID, {
      tailTurns: TAIL_TURNS_DEFAULT,
    })
    expect(session()?.detail?.turns_offset).toBe(4)
  })

  it("refetch falls back to a fresh tail when the total collapsed below the window start", async () => {
    seed({ detail: windowedDetail(4) })
    mockGet
      .mockResolvedValueOnce(
        windowedDetail(4, {
          turns: [],
          turns_total: 2,
          prefix_hash: "00000000000000aa",
        })
      )
      .mockResolvedValueOnce(windowedDetail(0))
    actions().refetchDetail(CID)
    await flush()
    expect(mockGet).toHaveBeenNthCalledWith(2, CID, {
      tailTurns: TAIL_TURNS_DEFAULT,
    })
    expect(session()?.detail?.turns_offset).toBe(0)
  })

  it("passes a legacy full response through untouched (old server)", async () => {
    seed({ detail: windowedDetail(2) })
    const legacy = windowedDetail(0, {
      turns_offset: null,
      turns_total: null,
      assistant_turns_before_offset: null,
      prefix_hash: null,
      uncovered_prefix_max_ts: null,
    })
    mockGet.mockResolvedValue(legacy)
    actions().refetchDetail(CID)
    await flush()
    expect(mockGet).toHaveBeenCalledTimes(1)
    expect(session()?.detail?.turns_offset).toBeNull()
    expect(session()?.detail?.turns).toHaveLength(FULL.length)
  })
})

describe("loadOlderTurns", () => {
  it("prepends a verified page and adopts its fingerprint", async () => {
    seed({ detail: windowedDetail(4) })
    mockGetTurns.mockResolvedValue(page(2, 4))
    actions().loadOlderTurns(CID)
    expect(session()?.loadingOlderTurns).toBe(true)
    await flush()
    const d = session()?.detail
    expect(mockGetTurns).toHaveBeenCalledWith(CID, 4, OLDER_TURNS_PAGE_SIZE)
    expect(d?.turns.map((t) => t.id)).toEqual([
      "turn-2",
      "turn-3",
      "turn-4",
      "turn-5",
    ])
    expect(d?.turns_offset).toBe(2)
    expect(d?.prefix_hash).toBe(hashPrefix(2))
    expect(d?.assistant_turns_before_offset).toBe(1)
    // The navigator's count of messages above the window follows the page.
    expect(d?.user_turns_before_offset).toBe(1)
    expect(session()?.loadingOlderTurns).toBe(false)
  })

  it("produces a NEW detail object so identity-keyed caches invalidate", async () => {
    const before = windowedDetail(4)
    seed({ detail: before })
    mockGetTurns.mockResolvedValue(page(2, 4))
    actions().loadOlderTurns(CID)
    await flush()
    expect(session()?.detail).not.toBe(before)
  })

  it("no-ops at offset 0, on legacy details, and while already loading", () => {
    seed({ detail: windowedDetail(0) })
    actions().loadOlderTurns(CID)
    seed({
      detail: windowedDetail(2, { turns_offset: null, prefix_hash: null }),
    })
    actions().loadOlderTurns(CID)
    seed({ detail: windowedDetail(4), loadingOlderTurns: true })
    actions().loadOlderTurns(CID)
    expect(mockGetTurns).not.toHaveBeenCalled()
  })

  it("waits out a detail load in flight instead of discarding it", async () => {
    // A refetch (a reload, an overlay fold) sets `detailLoading`, and only its
    // own result clears it. A page issued under it bumped the fetch generation,
    // so that result was dropped as stale and the session stayed loading for
    // good: auto-connect held shut, overlay folds stopped.
    seed({ detail: windowedDetail(4) })
    let land: (d: DbConversationDetail) => void = () => {}
    mockGet.mockImplementation(
      () =>
        new Promise<DbConversationDetail>((r) => {
          land = r
        })
    )
    mockGetTurns.mockResolvedValue(page(2, 4))
    actions().refetchDetail(CID)
    actions().loadOlderTurns(CID)
    expect(mockGetTurns).not.toHaveBeenCalled()

    land(windowedDetail(4))
    await flush()
    expect(session()?.detailLoading).toBe(false)
    expect(session()?.loadingOlderTurns).toBe(false)
  })

  it("rejects a page whose seam proof mismatches and resets via refetch", async () => {
    seed({ detail: windowedDetail(4) })
    mockGetTurns.mockResolvedValue(
      page(2, 4, { prefix_hash_before_index: "00000000000000ff" })
    )
    mockGet.mockResolvedValue(windowedDetail(4))
    actions().loadOlderTurns(CID)
    await flush()
    // No merge happened; the standard refetch path was invoked instead.
    expect(session()?.detail?.turns_offset).toBe(4)
    expect(session()?.loadingOlderTurns).toBe(false)
    expect(mockGet).toHaveBeenCalledWith(CID, { fromIndex: 4 })
  })

  it("drops a page that lost the fetch-generation race to a newer fetch", async () => {
    seed({ detail: windowedDetail(4) })
    let resolvePage: (p: ConversationTurnsPage) => void = () => {}
    mockGetTurns.mockImplementation(
      () =>
        new Promise<ConversationTurnsPage>((r) => {
          resolvePage = r
        })
    )
    actions().loadOlderTurns(CID)
    // A newer refetch supersedes the in-flight page…
    mockGet.mockResolvedValue(windowedDetail(4))
    actions().refetchDetail(CID)
    await flush()
    // …so the page must be discarded when it finally lands.
    resolvePage(page(2, 4))
    await flush()
    expect(session()?.detail?.turns_offset).toBe(4)
    expect(session()?.loadingOlderTurns).toBe(false)
  })

  it("a fork removes only the turns that existed when it was requested", async () => {
    // "Fork from here" re-points the row at a session whose history stops at
    // the chosen turn, so the turns this session streamed on the old session
    // are stale — but ONLY the ones present when the fork was asked for. The
    // fork RPC is a window in which a send can still start (a queued auto-
    // flush, a fast typist, another client), and such a turn runs on the
    // forked session, so a blanket clear would take it off screen. The stale
    // ids ride on the refetch so both land in one dispatch.
    seed({
      detail: windowedDetail(4),
      localTurns: [turn("parent-reply", "assistant", 9)],
    })
    let resolveDetail: (d: DbConversationDetail) => void = () => {}
    mockGet.mockImplementation(
      () =>
        new Promise<DbConversationDetail>((r) => {
          resolveDetail = r
        })
    )

    actions().refetchDetail(CID, {
      preserveLive: true,
      dropLiveTurnIds: ["parent-reply"],
    })
    await flush()

    // A reply the user started right after forking completes while the
    // response is still out.
    useConversationRuntimeStore.setState({
      byConversationId: new Map([
        [
          CID,
          {
            ...session()!,
            localTurns: [
              ...session()!.localTurns,
              turn("forked-reply", "assistant", 11),
            ],
          },
        ],
      ]),
    })

    resolveDetail(windowedDetail(4))
    await flush()
    expect(session()?.detailLoading).toBe(false)
    expect(session()?.detail?.turns_offset).toBe(4)
    expect(session()?.localTurns.map((t) => t.id)).toEqual(["forked-reply"])
  })

  it("a fork keeps an optimistic turn whose prompt will run on the fork", async () => {
    // A send that has not reached the agent yet leaves an optimistic user
    // turn standing. The backend refuses a fork while a turn is in flight, so
    // a fork that SUCCEEDS proves that prompt never ran on the old session —
    // it will run on the forked one. The panel therefore snapshots completed
    // turns only, and the reducer removes strictly what it was given.
    seed({
      detail: windowedDetail(4),
      localTurns: [turn("parent-reply", "assistant", 9)],
      optimisticTurns: [turn("pending-prompt", "user", 10)],
    })
    mockGet.mockResolvedValue(windowedDetail(4))
    actions().refetchDetail(CID, {
      preserveLive: true,
      dropLiveTurnIds: ["parent-reply"],
    })
    await flush()
    expect(session()?.localTurns).toEqual([])
    expect(session()?.optimisticTurns.map((t) => t.id)).toEqual([
      "pending-prompt",
    ])
  })

  it("a failed fork refetch removes nothing", async () => {
    // The removal is a property of the SUCCESS dispatch, so an error leaves
    // the timeline exactly as it was rather than stranding the row with
    // neither the pre-fork turns nor a new history.
    seed({
      detail: windowedDetail(4),
      localTurns: [turn("parent-reply", "assistant", 9)],
    })
    mockGet.mockRejectedValue(new Error("nope"))
    actions().refetchDetail(CID, {
      preserveLive: true,
      dropLiveTurnIds: ["parent-reply"],
    })
    await flush()
    expect(session()?.detailError).toBe("nope")
    expect(session()?.localTurns.map((t) => t.id)).toEqual(["parent-reply"])
  })

  it("dedupes turns already present at the seam", async () => {
    seed({ detail: windowedDetail(4) })
    // Malformed page that also carries the first loaded turn (turn-4).
    mockGetTurns.mockResolvedValue(page(2, 4, { turns: FULL.slice(2, 5) }))
    actions().loadOlderTurns(CID)
    await flush()
    const ids = session()?.detail?.turns.map((t) => t.id)
    expect(ids).toEqual(["turn-2", "turn-3", "turn-4", "turn-5"])
  })
})

describe("loadOlderTurnsThrough", () => {
  function deferredPage() {
    let resolve: (p: ConversationTurnsPage) => void = () => {}
    const promise = new Promise<ConversationTurnsPage>((r) => {
      resolve = r
    })
    return { promise, resolve }
  }

  it("resolves at once when the target is already loaded", async () => {
    seed({ detail: windowedDetail(2) })
    await expect(actions().loadOlderTurnsThrough(CID, 2)).resolves.toBe(true)
    expect(mockGetTurns).not.toHaveBeenCalled()
  })

  it("pages the target in, with at least a normal page of context", async () => {
    seed({ detail: windowedDetail(4) })
    mockGetTurns.mockResolvedValue(page(0, 4))
    await expect(actions().loadOlderTurnsThrough(CID, 2)).resolves.toBe(true)
    expect(mockGetTurns).toHaveBeenCalledTimes(1)
    expect(mockGetTurns).toHaveBeenCalledWith(CID, 4, OLDER_TURNS_PAGE_SIZE)
    expect(session()?.detail?.turns_offset).toBe(0)
    expect(session()?.loadingOlderTurns).toBe(false)
  })

  it("asks for the whole distance to a far target", async () => {
    // A window 400 turns down the transcript, target at 10: one request for
    // everything in between (the server clamps it if it has to).
    seed({
      detail: windowedDetail(4, {
        turns_offset: 400,
        turns_total: 402,
        prefix_hash: "00000000000000aa",
      }),
    })
    mockGetTurns.mockResolvedValue(
      page(0, 4, {
        turns_offset: 10,
        turns_total: 402,
        prefix_hash: "00000000000000bb",
        prefix_hash_before_index: "00000000000000aa",
      })
    )
    await expect(actions().loadOlderTurnsThrough(CID, 10)).resolves.toBe(true)
    expect(mockGetTurns).toHaveBeenCalledWith(CID, 400, 390)
    expect(session()?.detail?.turns_offset).toBe(10)
  })

  it("keeps paging until it gets there", async () => {
    seed({ detail: windowedDetail(4) })
    // The server hands back less than asked for (its clamp), twice.
    mockGetTurns
      .mockResolvedValueOnce(page(2, 4))
      .mockResolvedValueOnce(page(0, 2))
    await expect(actions().loadOlderTurnsThrough(CID, 0)).resolves.toBe(true)
    expect(mockGetTurns).toHaveBeenNthCalledWith(
      1,
      CID,
      4,
      OLDER_TURNS_PAGE_SIZE
    )
    expect(mockGetTurns).toHaveBeenNthCalledWith(
      2,
      CID,
      2,
      OLDER_TURNS_PAGE_SIZE
    )
    expect(session()?.detail?.turns.map((t) => t.id)).toEqual(
      FULL.map((t) => t.id)
    )
  })

  it("waits out a page already in flight instead of giving up", async () => {
    seed({ detail: windowedDetail(4) })
    const first = deferredPage()
    mockGetTurns
      .mockReturnValueOnce(first.promise)
      .mockResolvedValueOnce(page(0, 2))
    // The near-top trigger fired first.
    actions().loadOlderTurns(CID)
    const reveal = actions().loadOlderTurnsThrough(CID, 0)
    await flush()
    expect(mockGetTurns).toHaveBeenCalledTimes(1)
    first.resolve(page(2, 4))
    await expect(reveal).resolves.toBe(true)
    expect(mockGetTurns).toHaveBeenCalledTimes(2)
    expect(session()?.detail?.turns_offset).toBe(0)
  })

  it("gives up on a broken seam, which resets the window", async () => {
    seed({ detail: windowedDetail(4) })
    mockGetTurns.mockResolvedValue(
      page(0, 4, { prefix_hash_before_index: "00000000000000ff" })
    )
    mockGet.mockResolvedValue(windowedDetail(4))
    await expect(actions().loadOlderTurnsThrough(CID, 0)).resolves.toBe(false)
    expect(mockGetTurns).toHaveBeenCalledTimes(1)
    expect(mockGet).toHaveBeenCalledWith(CID, { fromIndex: 4 })
  })

  it("gives up on a failed page", async () => {
    seed({ detail: windowedDetail(4) })
    mockGetTurns.mockRejectedValue(new Error("offline"))
    await expect(actions().loadOlderTurnsThrough(CID, 0)).resolves.toBe(false)
    expect(mockGetTurns).toHaveBeenCalledTimes(1)
    expect(session()?.loadingOlderTurns).toBe(false)
  })

  it("gives up while a detail load is in flight", async () => {
    seed({ detail: windowedDetail(4), detailLoading: true })
    await expect(actions().loadOlderTurnsThrough(CID, 0)).resolves.toBe(false)
    expect(mockGetTurns).not.toHaveBeenCalled()
  })

  it("gives up without a windowed detail", async () => {
    seed({})
    await expect(actions().loadOlderTurnsThrough(CID, 0)).resolves.toBe(false)
    expect(mockGetTurns).not.toHaveBeenCalled()
  })
})

describe("watermark overlay retirement with window coverage", () => {
  const overlayIn = { turn: turn("bg-in", "assistant", 5), watermark: 100 }
  const overlayOut = { turn: turn("bg-out", "assistant", 1), watermark: 90 }
  const overlayAhead = {
    turn: turn("bg-ahead", "assistant", 9),
    watermark: 900,
  }

  it("full coverage retires all caught-up overlays (legacy rule)", async () => {
    seed({ backgroundTurns: [overlayIn, overlayOut, overlayAhead] })
    mockGet.mockResolvedValue(windowedDetail(0, { transcript_watermark: 500 }))
    actions().refetchDetail(CID)
    await flush()
    expect(session()?.backgroundTurns.map((e) => e.turn.id)).toEqual([
      "bg-ahead",
    ])
  })

  it("windowed coverage keeps a caught-up overlay whose twin is before the window", async () => {
    seed({
      detail: windowedDetail(4),
      backgroundTurns: [overlayIn, overlayOut, overlayAhead],
    })
    mockGet.mockResolvedValue(windowedDetail(4, { transcript_watermark: 500 }))
    actions().refetchDetail(CID)
    await flush()
    // bg-in (ts 5 > uncovered max ts 3) retired; bg-out (ts 1 ≤ 3) kept —
    // its content is NOT in the loaded window, retiring it would vanish the
    // message; bg-ahead beyond the watermark kept.
    expect(session()?.backgroundTurns.map((e) => e.turn.id)).toEqual([
      "bg-out",
      "bg-ahead",
    ])
  })

  it("an overlay with a timestamp EQUAL to the boundary is kept (strictly greater)", async () => {
    const boundaryTwin = {
      turn: turn("bg-boundary", "assistant", 3),
      watermark: 80,
    }
    seed({ detail: windowedDetail(4), backgroundTurns: [boundaryTwin] })
    mockGet.mockResolvedValue(windowedDetail(4, { transcript_watermark: 500 }))
    actions().refetchDetail(CID)
    await flush()
    expect(session()?.backgroundTurns.map((e) => e.turn.id)).toEqual([
      "bg-boundary",
    ])
  })

  it("a prepended page widens coverage and retires newly-covered overlays", async () => {
    seed({
      detail: windowedDetail(4, { transcript_watermark: 500 }),
      backgroundTurns: [overlayOut],
    })
    mockGetTurns.mockResolvedValue(page(0, 4))
    actions().loadOlderTurns(CID)
    await flush()
    // Page start is 0 → full coverage → bg-out's twin is now loaded.
    expect(session()?.backgroundTurns).toEqual([])
  })
})

describe("syncTurnMetadata windowed gate", () => {
  const local = [turn("local-a", "assistant", 6)]

  it("patches from a boundary-anchored window when the fingerprint verifies", async () => {
    vi.useFakeTimers()
    seed({
      localTurns: local,
      historyAssistantBaseline: 3,
      batchBoundaryIndex: 6,
      batchBoundaryPrefixHash: hashPrefix(6),
    })
    const parsedNew: MessageTurn = {
      ...turn("turn-6", "assistant", 6),
      usage: {
        input_tokens: 10,
        output_tokens: 5,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
      },
    }
    mockGet.mockResolvedValue(
      windowedDetail(6, {
        turns: [parsedNew],
        turns_total: 7,
        assistant_turns_before_offset: 3,
        prefix_hash: hashPrefix(6),
        uncovered_prefix_max_ts: FULL[5].timestamp,
      })
    )
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(1600)
    expect(mockGet).toHaveBeenCalledWith(CID, { fromIndex: 6 })
    expect(session()?.localTurns[0]?.usage?.input_tokens).toBe(10)
  })

  it("skips turn patches entirely when the boundary fingerprint mismatches", async () => {
    vi.useFakeTimers()
    seed({
      localTurns: local,
      historyAssistantBaseline: 3,
      batchBoundaryIndex: 6,
      batchBoundaryPrefixHash: hashPrefix(6),
    })
    const parsedNew: MessageTurn = {
      ...turn("turn-6", "assistant", 6),
      usage: {
        input_tokens: 10,
        output_tokens: 5,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
      },
    }
    // Compaction between capture and sync: same offset, different prefix.
    mockGet.mockResolvedValue(
      windowedDetail(6, {
        turns: [parsedNew],
        turns_total: 7,
        prefix_hash: "00000000000000ff",
      })
    )
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(1600)
    // The poll keeps retrying (the metadata never lands), but usage must
    // never be pinned from an unverified window — however many rounds it
    // takes.
    await vi.advanceTimersByTimeAsync(120_000)
    expect(session()?.localTurns[0]?.usage).toBeUndefined()
  })

  it("legacy full response uses the global baseline math", async () => {
    vi.useFakeTimers()
    seed({
      localTurns: local,
      historyAssistantBaseline: 3,
      batchBoundaryIndex: null,
      batchBoundaryPrefixHash: null,
    })
    const parsedNew: MessageTurn = {
      ...turn("turn-6", "assistant", 6),
      usage: {
        input_tokens: 42,
        output_tokens: 5,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
      },
    }
    mockGet.mockResolvedValue(
      windowedDetail(0, {
        turns: [...FULL, parsedNew],
        turns_offset: null,
        turns_total: null,
        assistant_turns_before_offset: null,
        prefix_hash: null,
        uncovered_prefix_max_ts: null,
      })
    )
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(1600)
    expect(mockGet).toHaveBeenCalledWith(CID, undefined)
    expect(session()?.localTurns[0]?.usage?.input_tokens).toBe(42)
  })
})

/**
 * Which local reply each parsed round belongs to. A tab keeps every reply sent
 * in it, and only the batch's start says where the parse's rounds line up with
 * them: from that start when the parse is known to open there (the window, or
 * a legacy parse cut at the boundary), from the end when it may still hold
 * history (no boundary was captured).
 */
describe("syncTurnMetadata round anchoring", () => {
  const usage = (input: number) => ({
    input_tokens: input,
    output_tokens: 0,
    cache_creation_input_tokens: 0,
    cache_read_input_tokens: 0,
  })
  const reply = (
    id: string,
    secs: number,
    duration_ms: number,
    input: number
  ): MessageTurn => ({
    ...turn(id, "assistant", secs),
    duration_ms,
    usage: usage(input),
    completed_at: ts(secs),
  })
  const legacy = (turns: MessageTurn[]): DbConversationDetail =>
    windowedDetail(0, {
      turns,
      turns_offset: null,
      turns_total: null,
      assistant_turns_before_offset: null,
      prefix_hash: null,
      uncovered_prefix_max_ts: null,
    })

  it("cuts a legacy parse at the boundary, so a deduped viewer batch a round behind keeps its own stats", async () => {
    vi.useFakeTimers()
    // A viewer whose first prompt (turn-2) deduped against `detail`: the
    // boundary sits right after it, and the tab holds that prompt's reply,
    // the next prompt and its reply. The server ignores `fromIndex` and
    // returns the whole transcript, which has not reached the next prompt.
    seed({
      localTurns: [
        turn("live-r1", "assistant", 3),
        turn("live-p2", "user", 4),
        turn("live-r2", "assistant", 5),
      ],
      historyAssistantBaseline: 1,
      batchBoundaryIndex: 3,
      batchBoundaryPrefixHash: null,
    })
    mockGet.mockResolvedValue(
      legacy([
        turn("turn-0", "user", 0),
        reply("turn-1", 1, 5_000, 1),
        turn("turn-2", "user", 2),
        reply("turn-3", 3, 600_000, 10),
      ])
    )
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(1600)
    expect(mockGet).toHaveBeenCalledWith(CID, { fromIndex: 3 })
    expect(session()?.localTurns[0]?.duration_ms).toBe(600_000)
    // Not the first reply's 10 minutes — first-write-wins would keep them.
    expect(session()?.localTurns[2]?.duration_ms).toBeUndefined()
    expect(session()?.localTurns[2]?.usage).toBeUndefined()
  })

  it("pairs the window from the batch's start when another client's prompt is already on disk", async () => {
    vi.useFakeTimers()
    seed({
      localTurns: [
        turn("live-a", "user", 6),
        turn("live-b", "assistant", 7),
        turn("live-c", "user", 8),
        turn("live-d", "assistant", 9),
      ],
      historyAssistantBaseline: 3,
      batchBoundaryIndex: 6,
      batchBoundaryPrefixHash: hashPrefix(6),
    })
    mockGet.mockResolvedValue(
      windowedDetail(6, {
        turns: [
          {
            ...turn("turn-6", "user", 6),
            blocks: turn("live-a", "user", 6).blocks,
          },
          reply("turn-7", 7, 100, 1),
          {
            ...turn("turn-8", "user", 8),
            blocks: turn("live-c", "user", 8).blocks,
          },
          reply("turn-9", 9, 200, 2),
          // Another client's prompt and the start of its reply.
          turn("turn-10", "user", 10),
          reply("turn-11", 11, 400, 4),
        ],
        turns_total: 12,
      })
    )
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(1600)
    expect(session()?.localTurns[1]?.duration_ms).toBe(100)
    expect(session()?.localTurns[3]?.duration_ms).toBe(200)
    expect(session()?.localTurns[3]?.usage?.input_tokens).toBe(2)
  })

  it("re-anchors on the in-flight prompt after a load drops replies the batch held", async () => {
    vi.useFakeTimers()
    // The batch began after [hp, ha] and has one finished round. The owner
    // sends p2; a settled detail load that started before the send lands
    // while p2 is in flight, moves the finished round into `detail` and
    // drops it from `localTurns` — so the batch now starts at p2, not where
    // its boundary still points.
    seed({
      detail: legacy([turn("turn-0", "user", 0), reply("turn-1", 1, 1_000, 1)]),
      localTurns: [turn("live-p1", "user", 2), turn("live-l1", "assistant", 3)],
      historyAssistantBaseline: 1,
      batchBoundaryIndex: 2,
      batchBoundaryPrefixHash: null,
    })
    actions().appendOptimisticTurn(CID, turn("opt-p2", "user", 4), "tok-2")
    mockGet.mockResolvedValueOnce(
      legacy([
        turn("turn-0", "user", 0),
        reply("turn-1", 1, 1_000, 1),
        turn("turn-2", "user", 2),
        reply("turn-3", 3, 5_000, 5),
      ])
    )
    actions().refetchDetail(CID)
    await flush()
    expect(session()?.localTurns).toEqual([])
    // p2 lands where the loaded transcript ends.
    expect(session()?.batchBoundaryIndex).toBe(4)
    expect(session()?.historyAssistantBaseline).toBe(2)

    actions().completeTurn(CID, {
      id: "r2",
      role: "assistant",
      content: [{ type: "text", text: "done" }],
      startedAt: Date.parse(ts(5)),
    })
    mockGet.mockResolvedValue(
      legacy([
        turn("turn-0", "user", 0),
        reply("turn-1", 1, 1_000, 1),
        turn("turn-2", "user", 2),
        reply("turn-3", 3, 5_000, 5),
        turn("turn-4", "user", 4),
        reply("turn-5", 5, 600_000, 60),
      ])
    )
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(1600)
    const local = session()?.localTurns ?? []
    const newest = local[local.length - 1]
    expect(newest?.role).toBe("assistant")
    expect(newest?.duration_ms).toBe(600_000)
  })

  it("re-anchors on a fork back to the batch's boundary", async () => {
    vi.useFakeTimers()
    // A fork back to [hp, ha] — exactly the batch's boundary — drops the old
    // round from the transcript and from the tab. p2 was sent before the
    // fork's reload landed. By the time p2's reply settles, another client's
    // round is on disk too: paired from the end, it would take p2's place.
    seed({
      detail: legacy([turn("turn-0", "user", 0), reply("turn-1", 1, 1_000, 1)]),
      localTurns: [
        turn("live-old-p", "user", 2),
        turn("live-old-a", "assistant", 3),
      ],
      historyAssistantBaseline: 1,
      batchBoundaryIndex: 2,
      batchBoundaryPrefixHash: null,
    })
    actions().appendOptimisticTurn(CID, turn("opt-p2", "user", 4), "tok-2")
    mockGet.mockResolvedValueOnce(
      legacy([turn("turn-0", "user", 0), reply("turn-1", 1, 1_000, 1)])
    )
    actions().refetchDetail(CID, {
      preserveLive: true,
      dropLiveTurnIds: ["live-old-p", "live-old-a"],
    })
    await flush()
    expect(session()?.localTurns).toEqual([])
    expect(session()?.batchBoundaryIndex).toBe(2)

    actions().completeTurn(CID, {
      id: "r2",
      role: "assistant",
      content: [{ type: "text", text: "done" }],
      startedAt: Date.parse(ts(5)),
    })
    mockGet.mockResolvedValue(
      legacy([
        turn("turn-0", "user", 0),
        reply("turn-1", 1, 1_000, 1),
        // p2 as recorded: the same words the tab sent.
        {
          ...turn("turn-2", "user", 4),
          blocks: turn("opt-p2", "user", 4).blocks,
        },
        reply("turn-3", 5, 600_000, 60),
        turn("turn-4", "user", 6),
        reply("turn-5", 7, 5_000, 5),
      ])
    )
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(1600)
    const local = session()?.localTurns ?? []
    const newest = local[local.length - 1]
    expect(newest?.role).toBe("assistant")
    expect(newest?.duration_ms).toBe(600_000)
  })

  it("re-anchors past a fork that kept part of the batch", async () => {
    vi.useFakeTimers()
    // "Fork from here" on the batch's first reply: the forked transcript keeps
    // that round, and the follow-up p2 went out before the fork's reload
    // landed, inheriting the batch's old anchor at the round's start. Left
    // there, p2's reply would be paired with the round the fork kept.
    seed({
      detail: legacy([turn("turn-0", "user", 0), reply("turn-1", 1, 1_000, 1)]),
      localTurns: [turn("live-p1", "user", 2), turn("live-l1", "assistant", 3)],
      historyAssistantBaseline: 1,
      batchBoundaryIndex: 2,
      batchBoundaryPrefixHash: null,
    })
    actions().appendOptimisticTurn(CID, turn("opt-p2", "user", 4), "tok-2")
    mockGet.mockResolvedValueOnce(
      legacy([
        turn("turn-0", "user", 0),
        reply("turn-1", 1, 1_000, 1),
        turn("turn-2", "user", 2),
        reply("turn-3", 3, 5_000, 5),
      ])
    )
    actions().refetchDetail(CID, {
      preserveLive: true,
      dropLiveTurnIds: ["live-p1", "live-l1"],
    })
    await flush()
    expect(session()?.batchBoundaryIndex).toBe(4)

    actions().completeTurn(CID, {
      id: "r2",
      role: "assistant",
      content: [{ type: "text", text: "done" }],
      startedAt: Date.parse(ts(5)),
    })
    mockGet.mockResolvedValue(
      legacy([
        turn("turn-0", "user", 0),
        reply("turn-1", 1, 1_000, 1),
        turn("turn-2", "user", 2),
        reply("turn-3", 3, 5_000, 5),
        turn("turn-4", "user", 4),
        reply("turn-5", 5, 600_000, 60),
      ])
    )
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(1600)
    const local = session()?.localTurns ?? []
    const newest = local[local.length - 1]
    expect(newest?.role).toBe("assistant")
    expect(newest?.duration_ms).toBe(600_000)
  })

  it("re-anchors on the in-flight prompt when the reload already holds it", async () => {
    // The reload caught p2 on disk, stamped as the turn in flight: the batch
    // opens on that turn, not after it.
    seed({
      detail: legacy([turn("turn-0", "user", 0), reply("turn-1", 1, 1_000, 1)]),
      localTurns: [turn("live-p1", "user", 2), turn("live-l1", "assistant", 3)],
      historyAssistantBaseline: 1,
      batchBoundaryIndex: 2,
      batchBoundaryPrefixHash: null,
    })
    actions().appendOptimisticTurn(CID, turn("opt-p2", "user", 4), "tok-2")
    mockGet.mockResolvedValueOnce({
      ...legacy([
        turn("turn-0", "user", 0),
        reply("turn-1", 1, 1_000, 1),
        turn("opt-p2", "user", 4),
      ]),
      in_flight_user_turn_id: "opt-p2",
    })
    actions().refetchDetail(CID, {
      preserveLive: true,
      dropLiveTurnIds: ["live-p1", "live-l1"],
    })
    await flush()
    expect(session()?.batchBoundaryIndex).toBe(2)
    expect(session()?.historyAssistantBaseline).toBe(1)
  })

  it("does not take an earlier identical prompt for the one in flight", async () => {
    vi.useFakeTimers()
    // "continue" twice. The reload caught p1 before its reply flushed and
    // landed after p2 went out: its last turn is p1, with p2's very words.
    // Only the in-flight stamp could place p2, and there is none.
    const say = (id: string, secs: number): MessageTurn => ({
      ...turn(id, "user", secs),
      blocks: [{ type: "text", text: "continue" }],
    })
    seed({
      detail: legacy([turn("turn-0", "user", 0), reply("turn-1", 1, 1_000, 1)]),
      localTurns: [say("live-p1", 2), turn("live-l1", "assistant", 3)],
      historyAssistantBaseline: 1,
      batchBoundaryIndex: 2,
      batchBoundaryPrefixHash: null,
    })
    actions().appendOptimisticTurn(CID, say("opt-p2", 4), "tok-2")
    mockGet.mockResolvedValueOnce(
      legacy([
        turn("turn-0", "user", 0),
        reply("turn-1", 1, 1_000, 1),
        say("turn-2", 2),
      ])
    )
    actions().refetchDetail(CID)
    await flush()
    expect(session()?.batchBoundaryIndex).toBe(3)

    actions().completeTurn(CID, {
      id: "r2",
      role: "assistant",
      content: [{ type: "text", text: "done" }],
      startedAt: Date.parse(ts(5)),
    })
    mockGet.mockResolvedValue(
      legacy([
        turn("turn-0", "user", 0),
        reply("turn-1", 1, 1_000, 1),
        say("turn-2", 2),
        reply("turn-3", 3, 5_000, 5),
        say("turn-4", 4),
        reply("turn-5", 5, 600_000, 60),
      ])
    )
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(1600)
    const local = session()?.localTurns ?? []
    const newest = local[local.length - 1]
    expect(newest?.role).toBe("assistant")
    expect(newest?.duration_ms).toBe(600_000)
  })

  it("aligns from the end when no boundary was captured", async () => {
    vi.useFakeTimers()
    // A prompt that reached a tab whose detail never loaded: no boundary, so
    // the whole transcript comes back, history first.
    seed({
      localTurns: [turn("live-p", "user", 20), turn("live-r", "assistant", 21)],
    })
    mockGet.mockResolvedValue(
      legacy([
        turn("turn-0", "user", 0),
        reply("turn-1", 1, 5_000, 1),
        turn("turn-2", "user", 2),
        reply("turn-3", 3, 7_000, 2),
        turn("turn-4", "user", 20),
        reply("turn-5", 21, 1_234, 3),
      ])
    )
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(1600)
    expect(mockGet).toHaveBeenCalledWith(CID, undefined)
    expect(session()?.localTurns[1]?.duration_ms).toBe(1_234)
  })
})

/**
 * The agent's transcript flush races the ACP turn-end that starts this sync,
 * and for a batched/compressed log (deepseek) it can lose that race by many
 * seconds. Everything the reply's footer shows — model, tokens, completion
 * time — plus EVERY earlier reply's fork name rides on this one poll, so it
 * has to outlast the flush rather than give up at a fixed 4.5s and leave the
 * session stuck until the user reopens it.
 */
describe("syncTurnMetadata transcript-lag polling", () => {
  const BOUNDARY = 6
  /** Two live rounds: user, reply, user, reply (assistants at 1 and 3). */
  const liveTurns: MessageTurn[] = [
    turn("live-77-a", "user", 6),
    turn("live-77-b", "assistant", 7),
    turn("live-77-c", "user", 8),
    turn("live-77-d", "assistant", 9),
  ]
  const usage = {
    input_tokens: 10,
    output_tokens: 5,
    cache_creation_input_tokens: 0,
    cache_read_input_tokens: 0,
  }
  /** What the parser eventually writes for those same four turns. */
  const parsed: MessageTurn[] = [
    turn("turn-6", "user", 6),
    { ...turn("turn-7", "assistant", 7), usage, completed_at: ts(7) },
    turn("turn-8", "user", 8),
    { ...turn("turn-9", "assistant", 9), usage, completed_at: ts(9) },
  ]

  function parseWindow(upTo: number): DbConversationDetail {
    return windowedDetail(BOUNDARY, {
      turns: parsed.slice(0, upTo),
      turns_total: BOUNDARY + upTo,
    })
  }

  function seedBatch(overrides: Partial<ConversationRuntimeSession> = {}) {
    seed({
      localTurns: liveTurns,
      historyAssistantBaseline: 3,
      batchBoundaryIndex: BOUNDARY,
      batchBoundaryPrefixHash: hashPrefix(BOUNDARY),
      ...overrides,
    })
  }

  it("polls past the old two-attempt budget until the reply reaches disk", async () => {
    vi.useFakeTimers()
    seedBatch()
    // The prompt is on disk, the reply is not — twice over, i.e. past the
    // 1.5s + 3s this used to allow.
    mockGet
      .mockResolvedValueOnce(parseWindow(3))
      .mockResolvedValueOnce(parseWindow(3))
      .mockResolvedValue(parseWindow(4))
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(1600)
    await vi.advanceTimersByTimeAsync(3100)
    expect(mockGet).toHaveBeenCalledTimes(2)
    expect(session()?.localTurns[3]?.usage).toBeUndefined()
    await vi.advanceTimersByTimeAsync(5100)
    expect(mockGet).toHaveBeenCalledTimes(3)
    expect(session()?.localTurns[3]?.usage?.input_tokens).toBe(10)
    expect(session()?.localTurns[3]?.completed_at).toBe(ts(9))
  })

  it("names EARLIER replies as soon as the next prompt is on disk", async () => {
    vi.useFakeTimers()
    seedBatch()
    mockGet
      .mockResolvedValueOnce(parseWindow(3))
      .mockResolvedValueOnce(parseWindow(3))
      .mockResolvedValue(parseWindow(4))
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(1600)
    await vi.advanceTimersByTimeAsync(3100)
    // One reply short, the parse already names the FIRST reply: the second
    // prompt on disk closes its round. The newest reply is the thread's tail,
    // which forks where it should unnamed, and stays so once it lands.
    expect(session()?.localTurns[1]?.source_turn_id).toBe("turn-7")
    expect(session()?.localTurns[3]?.source_turn_id).toBeUndefined()
    await vi.advanceTimersByTimeAsync(5100)
    expect(session()?.localTurns[1]?.source_turn_id).toBe("turn-7")
    expect(session()?.localTurns[3]?.usage?.input_tokens).toBe(10)
    expect(session()?.localTurns[3]?.source_turn_id).toBeUndefined()
  })

  it("stops as soon as the newest reply is covered", async () => {
    vi.useFakeTimers()
    seedBatch()
    mockGet.mockResolvedValue(parseWindow(4))
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(40_000)
    expect(mockGet).toHaveBeenCalledTimes(1)
  })

  it("takes ONE more look when only the usage is outstanding", async () => {
    vi.useFakeTimers()
    // codex writes its `token_count` record as the line AFTER the agent
    // message, so a read can land with the reply (and its completion time)
    // on disk and the usage one line behind. One extra round covers that;
    // an agent that never reports usage at all (Cursor) costs the same one
    // extra round rather than the whole schedule.
    const noUsage = windowedDetail(BOUNDARY, {
      turns: parsed.map((t) => ({ ...t, usage: null })),
      turns_total: BOUNDARY + parsed.length,
    })
    seedBatch()
    mockGet.mockResolvedValue(noUsage)
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(40_000)
    expect(mockGet).toHaveBeenCalledTimes(2)
    expect(session()?.localTurns[3]?.completed_at).toBe(ts(9))

    mockGet.mockReset()
    seedBatch()
    mockGet.mockResolvedValueOnce(noUsage).mockResolvedValue(parseWindow(4))
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(40_000)
    expect(session()?.localTurns[3]?.usage?.input_tokens).toBe(10)
  })

  it("stops on a window that can never verify, keeps trying one that is merely behind", async () => {
    vi.useFakeTimers()
    // Same offset, rewritten prefix: compaction moved history under us, so
    // patches are pinned to [] for this batch however long we poll.
    seedBatch()
    mockGet.mockResolvedValue(
      windowedDetail(BOUNDARY, {
        turns: parsed,
        turns_total: BOUNDARY + parsed.length,
        prefix_hash: "00000000000000ff",
      })
    )
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(40_000)
    expect(mockGet).toHaveBeenCalledTimes(1)

    // An offset SHORT of the boundary is the transcript being behind
    // (`fromIndex` clamps to the total) — that one resolves itself.
    mockGet.mockReset()
    seedBatch()
    mockGet
      .mockResolvedValueOnce(
        windowedDetail(BOUNDARY - 1, { turns: [], turns_total: BOUNDARY - 1 })
      )
      .mockResolvedValue(parseWindow(4))
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(40_000)
    expect(mockGet).toHaveBeenCalledTimes(2)
    expect(session()?.localTurns[3]?.usage?.input_tokens).toBe(10)
  })

  it("skips the roundtrip while a prompt is in flight, then resumes", async () => {
    vi.useFakeTimers()
    seedBatch({ syncState: "awaiting_persist" })
    mockGet.mockResolvedValue(parseWindow(4))
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(1600)
    expect(mockGet).not.toHaveBeenCalled()
    actions().setSyncState(CID, "idle")
    await vi.advanceTimersByTimeAsync(3100)
    expect(mockGet).toHaveBeenCalledTimes(1)
    expect(session()?.localTurns[3]?.usage?.input_tokens).toBe(10)
  })

  it("stays on the schedule after a failed read", async () => {
    vi.useFakeTimers()
    seedBatch()
    mockGet
      .mockRejectedValueOnce(new Error("mid-write"))
      .mockResolvedValue(parseWindow(4))
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(1600)
    await vi.advanceTimersByTimeAsync(3100)
    expect(mockGet).toHaveBeenCalledTimes(2)
    expect(session()?.localTurns[3]?.usage?.input_tokens).toBe(10)
    expect(session()?.detailError).toBeNull()
  })

  it("gives up after the last delay rather than polling forever", async () => {
    vi.useFakeTimers()
    seedBatch()
    mockGet.mockResolvedValue(parseWindow(3))
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(120_000)
    expect(mockGet).toHaveBeenCalledTimes(5)
  })

  it("keeps polling for a completion clock the read did not carry", async () => {
    vi.useFakeTimers()
    // Tokens arrived, the end-marker has not: the old gate stopped here and the
    // footer stayed timeless until a reload.
    seedBatch()
    const clockless = windowedDetail(BOUNDARY, {
      turns: parsed.map((t) => ({ ...t, completed_at: null })),
      turns_total: BOUNDARY + parsed.length,
    })
    mockGet
      .mockResolvedValueOnce(clockless)
      .mockResolvedValueOnce(clockless)
      .mockResolvedValue(parseWindow(4))
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(40_000)
    expect(mockGet).toHaveBeenCalledTimes(3)
    expect(session()?.localTurns[3]?.completed_at).toBe(ts(9))
  })

  it("keeps reading for a stopped prompt that has no reply, then stops (#1576)", async () => {
    vi.useFakeTimers()
    // The turn before it is complete, so the newest reply asks for nothing.
    seedBatch({
      localTurns: [
        liveTurns[0],
        { ...liveTurns[1], usage, completed_at: ts(7) },
        liveTurns[2],
      ],
    })
    const withPrompt = windowedDetail(BOUNDARY, {
      turns: [
        parsed[0],
        parsed[1],
        {
          ...parsed[2],
          blocks: liveTurns[2].blocks,
          agent_message_id: "uuid-stopped",
        },
      ],
      turns_total: BOUNDARY + 3,
    })
    mockGet
      .mockResolvedValueOnce(parseWindow(2))
      .mockResolvedValueOnce(parseWindow(2))
      .mockResolvedValue(withPrompt)
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(120_000)
    expect(mockGet).toHaveBeenCalledTimes(3)
    expect(session()?.localTurns[2]?.agent_message_id).toBe("uuid-stopped")
  })

  it("reads once for a stopped prompt of an agent that names no prompts", async () => {
    vi.useFakeTimers()
    seedBatch({
      localTurns: [
        liveTurns[0],
        { ...liveTurns[1], usage, completed_at: ts(7) },
        liveTurns[2],
      ],
    })
    mockGet.mockResolvedValue(parseWindow(3))
    actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(120_000)
    expect(mockGet).toHaveBeenCalledTimes(1)
  })

  it("cancelling stops the poll mid-schedule", async () => {
    vi.useFakeTimers()
    seedBatch()
    mockGet.mockResolvedValue(parseWindow(3))
    const cancel = actions().syncTurnMetadata(CID)
    await vi.advanceTimersByTimeAsync(1600)
    expect(mockGet).toHaveBeenCalledTimes(1)
    cancel()
    await vi.advanceTimersByTimeAsync(120_000)
    expect(mockGet).toHaveBeenCalledTimes(1)
  })
})

describe("batch boundary capture", () => {
  it("captures global baseline + boundary + extended fingerprint on an owner send", () => {
    seed({ detail: windowedDetail(2) })
    actions().appendOptimisticTurn(CID, turn("opt-1", "user", 10), "tok-1")
    const s = session()
    // Window [2..6): 2 assistants in window + 1 before = 3 global.
    expect(s?.historyAssistantBaseline).toBe(3)
    expect(s?.batchBoundaryIndex).toBe(6)
    expect(s?.batchBoundaryPrefixHash).toBe(hashPrefix(6))
  })

  it("captures the seed fingerprint when no detail exists yet (fresh chat)", () => {
    // A fresh chat streams under a virtual (negative) runtime id until its
    // first send creates the row.
    const DRAFT = -CID
    useConversationRuntimeStore.setState({
      byConversationId: new Map([[DRAFT, emptySession(DRAFT)]]),
    })
    actions().appendOptimisticTurn(DRAFT, turn("opt-1", "user", 10), "tok-1")
    const s = useConversationRuntimeStore.getState().byConversationId.get(DRAFT)
    expect(s?.historyAssistantBaseline).toBe(0)
    expect(s?.batchBoundaryIndex).toBe(0)
    expect(s?.batchBoundaryPrefixHash).toBe(FNV_SEED_HEX)
  })

  it("claims no boundary when a persisted conversation's detail never loaded", () => {
    // Its history exists but was not read (a tab kept hidden since the
    // workspace restored), so no index can be the batch's start.
    seed({})
    actions().appendOptimisticTurn(CID, turn("opt-1", "user", 10), "tok-1")
    const s = session()
    expect(s?.historyAssistantBaseline).toBeNull()
    expect(s?.batchBoundaryIndex).toBeNull()
    expect(s?.batchBoundaryPrefixHash).toBeNull()
  })

  it("captures a null fingerprint under a legacy detail (gate disabled)", () => {
    seed({
      detail: windowedDetail(0, {
        turns_offset: null,
        turns_total: null,
        assistant_turns_before_offset: null,
        prefix_hash: null,
      }),
    })
    actions().appendOptimisticTurn(CID, turn("opt-1", "user", 10), "tok-1")
    const s = session()
    expect(s?.historyAssistantBaseline).toBe(3)
    expect(s?.batchBoundaryIndex).toBe(FULL.length)
    expect(s?.batchBoundaryPrefixHash).toBeNull()
  })
})

describe("olderTurnsPrependEpoch (explicit shift signal)", () => {
  it("bumps exactly on a successful prepend — including the final page", async () => {
    seed({ detail: windowedDetail(4) })
    mockGetTurns.mockResolvedValueOnce(page(2, 4))
    actions().loadOlderTurns(CID)
    await flush()
    expect(session()?.olderTurnsPrependEpoch).toBe(1)

    // Final page reaches offset 0: epoch still bumps on the same commit that
    // turns the loader row off (hasOlder false) — the viewport must not jump
    // even though the loader row unmounts.
    mockGetTurns.mockResolvedValueOnce(page(0, 2))
    actions().loadOlderTurns(CID)
    await flush()
    expect(session()?.detail?.turns_offset).toBe(0)
    expect(session()?.olderTurnsPrependEpoch).toBe(2)
  })

  it("does not bump on refetch, rejected seam, or generation-raced pages", async () => {
    seed({ detail: windowedDetail(4) })
    // Plain window refresh: no prepend.
    mockGet.mockResolvedValue(windowedDetail(4))
    actions().refetchDetail(CID)
    await flush()
    expect(session()?.olderTurnsPrependEpoch).toBe(0)

    // Seam-rejected page: no prepend.
    mockGetTurns.mockResolvedValueOnce(
      page(2, 4, { prefix_hash_before_index: "00000000000000ff" })
    )
    actions().loadOlderTurns(CID)
    await flush()
    expect(session()?.olderTurnsPrependEpoch).toBe(0)

    // Generation-raced page: superseded by a newer refetch → dropped.
    let resolvePage: (p: ConversationTurnsPage) => void = () => {}
    mockGetTurns.mockImplementationOnce(
      () =>
        new Promise<ConversationTurnsPage>((r) => {
          resolvePage = r
        })
    )
    actions().loadOlderTurns(CID)
    actions().refetchDetail(CID)
    await flush()
    resolvePage(page(2, 4))
    await flush()
    expect(session()?.olderTurnsPrependEpoch).toBe(0)
  })

  it("does not resurrect a ghost session when the tab closed mid-page", async () => {
    seed({ detail: windowedDetail(4) })
    let resolvePage: (p: ConversationTurnsPage) => void = () => {}
    mockGetTurns.mockImplementationOnce(
      () =>
        new Promise<ConversationTurnsPage>((r) => {
          resolvePage = r
        })
    )
    actions().loadOlderTurns(CID)
    // Tab closes: the session is removed while the page is in flight.
    useConversationRuntimeStore.setState({ byConversationId: new Map() })
    resolvePage(page(2, 4))
    await flush()
    expect(session()).toBeUndefined()
  })
})
