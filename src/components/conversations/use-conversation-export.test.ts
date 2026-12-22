import { act, renderHook } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import type { DbConversationDetail, MessageTurn } from "@/lib/types"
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
vi.mock("@/stores/conversation-runtime-store", () => ({
  getRuntimeSession: (id: number) => h.sessions.get(id) ?? null,
}))

import { useConversationExport } from "./use-conversation-export"

const ROW_ID = 42
const DRAFT_ID = -7

const turn = (id: string) => ({ id }) as MessageTurn
const detailOf = (...ids: string[]) =>
  ({ summary: { id: ROW_ID }, turns: ids.map(turn) }) as DbConversationDetail
const sessionOf = (session: Partial<ConversationRuntimeSession>) => ({
  dbConversationId: null,
  detail: null,
  localTurns: [],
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
    h.getFolderConversation.mockResolvedValue(detailOf("a", "b", "c"))
  })

  it("exports a tab that started as a draft from its saved row", async () => {
    h.sessions.set(
      DRAFT_ID,
      sessionOf({ dbConversationId: ROW_ID, localTurns: [turn("a")] })
    )

    expect(await exportedTurns(DRAFT_ID)).toEqual(["a", "b", "c"])
    expect(h.getFolderConversation).toHaveBeenCalledWith(ROW_ID)
  })

  it("includes turns completed after the detail was loaded", async () => {
    h.sessions.set(
      ROW_ID,
      sessionOf({ detail: detailOf("a"), localTurns: [turn("b"), turn("c")] })
    )

    expect(await exportedTurns()).toEqual(["a", "b", "c"])
  })

  it("uses the loaded detail when nothing was added since", async () => {
    h.sessions.set(ROW_ID, sessionOf({ detail: detailOf("a", "b") }))

    expect(await exportedTurns()).toEqual(["a", "b"])
    expect(h.getFolderConversation).not.toHaveBeenCalled()
  })
})
