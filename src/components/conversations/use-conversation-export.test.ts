import { act, renderHook } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import type { DbConversationDetail, MessageTurn } from "@/lib/types"
import { extendPrefixFingerprint, FNV_SEED_HEX } from "@/lib/turn-window"
import type { ConversationRuntimeSession } from "@/stores/conversation-runtime-store"

const h = vi.hoisted(() => ({
  sessions: new Map<number, unknown>(),
  getFolderConversation: vi.fn(),
  exportAsMarkdown: vi.fn(),
}))

vi.mock("next-intl", () => ({ useTranslations: () => (key: string) => key }))
vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }))
vi.mock("@/contexts/task-context", () => ({
  useTaskContext: () => ({ addTask: vi.fn(), updateTask: vi.fn() }),
}))
vi.mock("@/lib/use-export-labels", () => ({ useExportLabels: () => ({}) }))
vi.mock("@/lib/api", () => ({
  getFolderConversation: h.getFolderConversation,
}))
vi.mock("@/lib/export-conversation", () => ({
  exportAsMarkdown: h.exportAsMarkdown,
  exportAsHtml: vi.fn(),
  exportAsImage: vi.fn(),
  ExportTooLongError: class extends Error {},
}))
vi.mock("@/stores/conversation-runtime-store", async (importOriginal) => ({
  ...(await importOriginal<object>()),
  getRuntimeSession: (id: number) => h.sessions.get(id) ?? null,
}))

import { useConversationExport } from "./use-conversation-export"

const ROW_ID = 42
const DRAFT_ID = -7

/** `u…` is a prompt, anything else a reply; the text is the id's first two
 *  characters, so `r1` and `r1-live` are one reply under two names. */
const turn = (id: string): MessageTurn => ({
  id,
  role: id.startsWith("u") ? "user" : "assistant",
  blocks: [{ type: "text", text: id.slice(0, 2) }],
  timestamp: `2026-01-01T00:00:0${id[1]}.000Z`,
})
const detailOf = (...ids: string[]) =>
  ({ summary: { id: ROW_ID }, turns: ids.map(turn) }) as DbConversationDetail
/** Where a batch of new turns starts, after the history `ids`. */
const batchAfter = (...ids: string[]) => ({
  batchBoundaryIndex: ids.length,
  batchBoundaryPrefixHash: extendPrefixFingerprint(FNV_SEED_HEX, ids.map(turn)),
})
/** The fields that make a detail a tail window starting at `offset`. */
const windowAt = (offset: number) => ({
  turns_offset: offset,
  turns_total: offset + 2,
  prefix_hash: FNV_SEED_HEX,
})
const sessionOf = (session: Partial<ConversationRuntimeSession>) => ({
  dbConversationId: null,
  detail: null,
  localTurns: [],
  backgroundTurns: [],
  pendingOutOfTurnContent: false,
  batchBoundaryIndex: null,
  batchBoundaryPrefixHash: null,
  ...session,
})

async function exportedTurns(runtimeId?: number) {
  const { result } = renderHook(() => useConversationExport(ROW_ID, runtimeId))
  await act(() => result.current.exportMarkdown())
  return h.exportAsMarkdown.mock.calls[0]?.[0].turns.map(
    (t: MessageTurn) => t.id
  )
}

describe("useConversationExport", () => {
  beforeEach(() => {
    vi.clearAllMocks()
    h.sessions.clear()
    h.exportAsMarkdown.mockResolvedValue("saved")
    h.getFolderConversation.mockResolvedValue(detailOf("u1", "r1", "u2", "r2"))
  })

  it("exports a tab that started as a draft from its saved row", async () => {
    h.getFolderConversation.mockResolvedValue(detailOf("u1", "r1"))
    h.sessions.set(
      DRAFT_ID,
      sessionOf({
        dbConversationId: ROW_ID,
        localTurns: [turn("u1-live"), turn("r1-live")],
        ...batchAfter(),
      })
    )

    expect(await exportedTurns(DRAFT_ID)).toEqual(["u1", "r1"])
    expect(h.getFolderConversation).toHaveBeenCalledWith(ROW_ID)
  })

  it("includes turns completed after the detail was loaded", async () => {
    h.sessions.set(
      ROW_ID,
      sessionOf({
        detail: detailOf("u1", "r1"),
        localTurns: [turn("u2-live"), turn("r2-live")],
        ...batchAfter("u1", "r1"),
      })
    )

    expect(await exportedTurns()).toEqual(["u1", "r1", "u2", "r2"])
  })

  it.each([
    ["nothing of the new round", ["u1", "r1"]],
    ["the new prompt alone", ["u1", "r1", "u2"]],
    ["the reply's first part", ["u1", "r1", "u2", "p2"]],
  ])("keeps the newest reply when the file holds %s", async (_, onDisk) => {
    h.getFolderConversation.mockResolvedValue(detailOf(...onDisk))
    h.sessions.set(
      ROW_ID,
      sessionOf({
        detail: detailOf("u1", "r1"),
        localTurns: [turn("u2-live"), turn("r2-live")],
        ...batchAfter("u1", "r1"),
      })
    )

    expect(await exportedTurns()).toEqual(["u1", "r1", "u2-live", "r2-live"])
  })

  it("keeps the file's turns when its history was rewritten", async () => {
    h.getFolderConversation.mockResolvedValue(detailOf("r3", "u4"))
    h.sessions.set(
      ROW_ID,
      sessionOf({
        detail: detailOf("u1", "r1"),
        localTurns: [turn("u2-live"), turn("r2-live")],
        ...batchAfter("u1", "r1"),
      })
    )

    expect(await exportedTurns()).toEqual(["r3", "u4"])
  })

  it("includes a turn that completes while the file is read", async () => {
    const session = { detail: detailOf("u1", "r1"), ...batchAfter("u1", "r1") }
    h.sessions.set(
      ROW_ID,
      sessionOf({
        ...session,
        detail: { ...session.detail, ...windowAt(1) },
      })
    )
    h.getFolderConversation.mockImplementation(async () => {
      h.sessions.set(
        ROW_ID,
        sessionOf({
          ...session,
          localTurns: [turn("u2-live"), turn("r2-live")],
        })
      )
      return detailOf("u1", "r1", "u2")
    })

    expect(await exportedTurns()).toEqual(["u1", "r1", "u2-live", "r2-live"])
  })

  it.each([
    ["shown", { backgroundTurns: [{ turn: turn("x2"), watermark: 1 }] }],
    ["not shown yet", { pendingOutOfTurnContent: true }],
  ])("never drops an out-of-turn reply %s", async (_, state) => {
    // The file has it, and is still missing the reply to the newest prompt.
    h.getFolderConversation.mockResolvedValue(detailOf("u1", "r1", "x2", "u3"))
    h.sessions.set(
      ROW_ID,
      sessionOf({
        detail: detailOf("u1", "r1"),
        localTurns: [turn("u3-live"), turn("r3-live")],
        ...batchAfter("u1", "r1"),
        ...state,
      })
    )

    expect(await exportedTurns()).toEqual(["u1", "r1", "x2", "u3"])
  })

  it.each([
    [
      "shown beside the detail",
      { backgroundTurns: [{ turn: turn("r2"), watermark: 1 }] },
    ],
    ["not shown yet", { pendingOutOfTurnContent: true }],
  ])("reads the file for out-of-turn replies %s", async (_, state) => {
    h.sessions.set(
      ROW_ID,
      sessionOf({ detail: detailOf("u1", "r1"), ...state })
    )

    expect(await exportedTurns()).toEqual(["u1", "r1", "u2", "r2"])
  })

  it.each([
    [
      "with the turns completed since",
      { localTurns: [turn("u2-live"), turn("r2-live")] },
      ["u1", "r1", "u2-live", "r2-live"],
    ],
    [
      "beside an out-of-turn reply",
      { pendingOutOfTurnContent: true },
      ["u1", "r1"],
    ],
  ])(
    "exports what is loaded when the file is gone, %s",
    async (_, state, ids) => {
      h.getFolderConversation.mockResolvedValue(detailOf())
      h.sessions.set(
        ROW_ID,
        sessionOf({
          detail: detailOf("u1", "r1"),
          ...batchAfter("u1", "r1"),
          ...state,
        })
      )

      expect(await exportedTurns()).toEqual(ids)
    }
  )

  it("fails rather than export an empty file for a part of a chat", async () => {
    h.getFolderConversation.mockResolvedValue(detailOf())
    h.sessions.set(
      ROW_ID,
      sessionOf({ detail: { ...detailOf("u2", "r2"), ...windowAt(2) } })
    )
    const logged = vi.spyOn(console, "error").mockImplementation(() => {})

    expect(await exportedTurns()).toBeUndefined()
    expect(h.exportAsMarkdown).not.toHaveBeenCalled()
    expect(logged).toHaveBeenCalled()
    logged.mockRestore()
  })

  it("uses the loaded detail when nothing was added since", async () => {
    h.sessions.set(ROW_ID, sessionOf({ detail: detailOf("u1", "r1") }))

    expect(await exportedTurns()).toEqual(["u1", "r1"])
    expect(h.getFolderConversation).not.toHaveBeenCalled()
  })
})
