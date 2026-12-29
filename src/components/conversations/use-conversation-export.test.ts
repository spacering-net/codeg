import { act, renderHook } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import {
  FIXTURE_CONNECTION,
  fixtureTranscript,
  replyItem,
  userItem,
} from "@/components/message/__fixtures__/runtime-session"
import type {
  Item,
  OlderCursor,
  TranscriptPage,
  TranscriptSnapshot,
  TurnSummary,
} from "@/lib/agent-contract"
import type { ExportConversationData } from "@/lib/export-conversation"
import type { DbConversationDetail, MessageTurn } from "@/lib/types"
import type { ConversationRuntimeSession } from "@/stores/conversation-runtime-store"

const h = vi.hoisted(() => ({
  sessions: new Map<number, unknown>(),
  getFolderConversation: vi.fn(),
  getTranscriptSnapshot: vi.fn(),
  getTranscriptPage: vi.fn(),
  getTranscriptItems: vi.fn(),
  getReplyStats: vi.fn(),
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
vi.mock("@/lib/api/transcript", () => ({
  getTranscriptSnapshot: h.getTranscriptSnapshot,
  getTranscriptPage: h.getTranscriptPage,
  getTranscriptItems: h.getTranscriptItems,
  isStaleTranscriptCursor: (err: unknown) =>
    (err as { stale?: boolean } | null)?.stale === true,
}))
vi.mock("@/lib/api/reply-stats", () => ({ getReplyStats: h.getReplyStats }))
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
const PREFIX_HASH = "cbf29ce484222325"

/** `u…` is a prompt, anything else a reply; the text is the id's first two
 *  characters. */
const turn = (id: string): MessageTurn => ({
  id,
  role: id.startsWith("u") ? "user" : "assistant",
  blocks: [{ type: "text", text: id.slice(0, 2) }],
  timestamp: `2026-01-01T00:00:0${id[1]}.000Z`,
})
const detailOf = (...ids: string[]) =>
  ({ summary: { id: ROW_ID }, turns: ids.map(turn) }) as DbConversationDetail
/** The fields that make a detail a tail window starting at `offset`. */
const windowAt = (offset: number) => ({
  turns_offset: offset,
  turns_total: offset + 2,
  prefix_hash: PREFIX_HASH,
})
const ended = (turnId: string): TurnSummary => ({
  turn_id: turnId,
  attempt: 1,
  stop_reason: "end_turn",
})
/** The transcript the store holds for a conversation `FIXTURE_CONNECTION`
 *  follows; the export reads its own. */
const followed = () =>
  fixtureTranscript([ended("t9")], [userItem("u9", "t9", "u9")])
const sessionOf = (session: Partial<ConversationRuntimeSession>) => ({
  dbConversationId: null,
  detail: null,
  transcript: null,
  ...session,
})
/** A saved conversation `FIXTURE_CONNECTION` follows. */
const followedSession = () =>
  sessionOf({ detail: detailOf("x1"), transcript: followed() })
const WHOLE = ["u1", "r1", "u2", "c2", "u3", "c3"]

/** A finished tool call `id` in turn `turnId`, its payload left out when
 *  `output` is absent (as a snapshot trims it). */
const toolItem = (id: string, turnId: string, output?: string): Item => ({
  id,
  turn_id: turnId,
  status: "completed",
  type: "tool_call",
  name: "tool",
  canonical: "other",
  ...(output === undefined ? {} : { input: { q: id }, output }),
})
const cursor = (before: number): OlderCursor => ({
  before,
  prefix_hash: PREFIX_HASH,
})

async function exported(
  runtimeId?: number
): Promise<ExportConversationData | undefined> {
  const { result } = renderHook(() => useConversationExport(ROW_ID, runtimeId))
  await act(() => result.current.exportMarkdown())
  return h.exportAsMarkdown.mock.calls[0]?.[0]
}

async function exportedTurnsWhole(runtimeId?: number) {
  return (await exported(runtimeId))?.turns
}

async function exportedTurns(runtimeId?: number) {
  return (await exportedTurnsWhole(runtimeId))?.map((t) => t.id)
}

/** Whether the export failed: nothing saved, the failure logged. */
async function exportFails(runtimeId?: number): Promise<boolean> {
  const logged = vi.spyOn(console, "error").mockImplementation(() => {})
  const turns = await exportedTurns(runtimeId)
  const failed =
    turns === undefined &&
    !h.exportAsMarkdown.mock.calls.length &&
    logged.mock.calls.length > 0
  logged.mockRestore()
  return failed
}

describe("useConversationExport: a conversation a connection follows", () => {
  // The newest round in the snapshot, two older pages behind it; a call in
  // the snapshot and one in the first page come trimmed.
  const SNAPSHOT: TranscriptSnapshot = {
    seq: 9,
    turns: [ended("t3")],
    items: [
      userItem("u3", "t3", "u3"),
      toolItem("c3", "t3"),
      replyItem("r3", "t3", "r3", "completed"),
    ],
    trimmed: ["c3"],
    session: {},
    older: cursor(2),
  }
  const PAGE_2: TranscriptPage = {
    seq: 9,
    turns: [ended("t2")],
    items: [
      userItem("u2", "t2", "u2"),
      toolItem("c2", "t2"),
      replyItem("r2", "t2", "r2", "completed"),
    ],
    trimmed: ["c2"],
    older: cursor(1),
  }
  const PAGE_1: TranscriptPage = {
    seq: 9,
    turns: [ended("t1")],
    items: [
      userItem("u1", "t1", "u1"),
      replyItem("r1", "t1", "r1", "completed"),
    ],
  }
  const SWITCHED: Item = {
    id: "m1",
    status: "completed",
    type: "segment_boundary",
    from_instance: "claude_code",
    to_instance: "codex",
    method: "fresh_with_handoff",
    reason: "manual",
  }
  const LOST: Item = {
    id: "s1:gap",
    status: "completed",
    type: "notice",
    severity: "warning",
    text: "missing",
    code: "history_unreadable",
  }

  beforeEach(() => {
    vi.clearAllMocks()
    h.sessions.clear()
    h.exportAsMarkdown.mockResolvedValue("saved")
    h.getFolderConversation.mockResolvedValue(detailOf("x1"))
    h.getTranscriptSnapshot.mockResolvedValue(SNAPSHOT)
    h.getTranscriptPage.mockImplementation(
      async (_: string, at: OlderCursor) => (at.before === 2 ? PAGE_2 : PAGE_1)
    )
    // An answer that has room for one.
    h.getTranscriptItems.mockImplementation(
      async (_: string, [id, ...rest]: string[]) => ({
        items: [toolItem(id, `t${id[1]}`, `${id} read back`)],
        rest,
      })
    )
    h.getReplyStats.mockResolvedValue([])
  })

  it("exports the whole transcript, its trimmed calls read back", async () => {
    const session = followedSession()
    h.sessions.set(ROW_ID, session)

    const turns = await exportedTurnsWhole()
    // A reply is one message, named after its first item.
    expect(turns?.map((t) => t.id)).toEqual(WHOLE)
    expect(JSON.stringify(turns?.[3])).toContain("c2 read back")
    expect(JSON.stringify(turns?.[5])).toContain("c3 read back")
    expect(h.getTranscriptSnapshot).toHaveBeenCalledWith(FIXTURE_CONNECTION)
    expect(h.getTranscriptPage.mock.calls).toEqual([
      [FIXTURE_CONNECTION, cursor(2)],
      [FIXTURE_CONNECTION, cursor(1)],
    ])
    expect(h.getTranscriptItems).toHaveBeenCalledTimes(2)
    // The saved record is not read, and the store's session is left as is.
    expect(h.getFolderConversation).not.toHaveBeenCalled()
    expect(h.sessions.get(ROW_ID)).toBe(session)
    expect(session.transcript).toEqual(followed())
  })

  it("exports each reply's numbers with it", async () => {
    const usage = {
      input_tokens: 12,
      output_tokens: 34,
      cache_creation_input_tokens: 0,
      cache_read_input_tokens: 0,
    }
    // Named by the last item of the reply, which goes by its first.
    h.getReplyStats.mockResolvedValue([
      { item_id: "r1", usage, models: ["m-1"] },
      { item_id: "r3", models: ["m-1", "m-2"] },
    ])
    h.getTranscriptSnapshot.mockResolvedValue({
      ...SNAPSHOT,
      items: SNAPSHOT.items?.map((item, i) => ({
        ...item,
        at: `2026-01-01T00:00:0${i}.000Z`,
      })),
    })
    h.sessions.set(
      DRAFT_ID,
      sessionOf({ dbConversationId: ROW_ID, transcript: followed() })
    )

    const turns = await exportedTurnsWhole(DRAFT_ID)
    expect(h.getReplyStats).toHaveBeenCalledWith(ROW_ID, FIXTURE_CONNECTION)
    expect(
      turns?.map(({ id, usage, model, duration_ms }) => ({
        id,
        usage,
        model,
        duration_ms,
      }))
    ).toEqual([
      { id: "u1" },
      { id: "r1", usage, model: "m-1" },
      { id: "u2" },
      { id: "c2" },
      { id: "u3" },
      { id: "c3", model: "m-1, m-2", duration_ms: 2000 },
    ])
  })

  it("exports each message with the agent that was there for it", async () => {
    h.getTranscriptPage.mockImplementation(
      async (_: string, at: OlderCursor): Promise<TranscriptPage> =>
        at.before === 2
          ? { ...PAGE_2, items: [SWITCHED, ...(PAGE_2.items ?? [])] }
          : PAGE_1
    )
    h.getTranscriptSnapshot.mockResolvedValue({
      ...SNAPSHOT,
      session: { instance: "codex" },
    })
    // The detail in the store is from before.
    h.sessions.set(ROW_ID, followedSession())
    const now = {
      summary: { id: ROW_ID, agent_type: "codex" },
      session_stats: { total_duration_ms: 7 },
      agent_stats: [{ agent_type: "claude_code" }, { agent_type: "codex" }],
    }
    h.getFolderConversation.mockResolvedValue(now)

    const data = await exported()
    expect(h.getFolderConversation).toHaveBeenCalledExactlyOnceWith(ROW_ID, {
      tailTurns: 1,
    })
    expect(data).toMatchObject({
      summary: now.summary,
      sessionStats: now.session_stats,
      agentStats: now.agent_stats,
    })
    expect(data?.turns.map((t, i) => [t.id, data.turnAgents?.[i]])).toEqual([
      ["u1", "claude_code"],
      ["r1", "claude_code"],
      ["u2", "codex"],
      ["c2", "codex"],
      ["u3", "codex"],
      ["c3", "codex"],
    ])
  })

  it("names the agent that said it all when another took over at the end", async () => {
    h.getTranscriptSnapshot.mockResolvedValue({
      ...SNAPSHOT,
      items: [...(SNAPSHOT.items ?? []), SWITCHED],
      session: { instance: "codex" },
    })
    h.sessions.set(ROW_ID, followedSession())

    const data = await exported()
    expect(data?.turns).toHaveLength(WHOLE.length)
    expect(new Set(data?.turnAgents)).toEqual(new Set(["claude_code"]))
  })

  it("says where a part of the conversation is missing", async () => {
    h.getTranscriptPage.mockImplementation(
      async (_: string, at: OlderCursor): Promise<TranscriptPage> =>
        at.before === 2
          ? { ...PAGE_2, items: [LOST, ...(PAGE_2.items ?? [])] }
          : PAGE_1
    )
    h.sessions.set(ROW_ID, followedSession())

    const turns = await exportedTurnsWhole()
    expect(turns?.map((t) => t.id)).toEqual([
      ...WHOLE.slice(0, 2),
      LOST.id,
      ...WHOLE.slice(2),
    ])
    expect(turns?.[2]).toMatchObject({
      role: "system",
      blocks: [{ type: "text", text: "notice.history_unreadable" }],
    })
  })

  it("names no agents while there was only one, and reads nothing for it", async () => {
    const loaded = followedSession()
    h.sessions.set(ROW_ID, loaded)

    const data = await exported()
    expect(data?.turns).toHaveLength(WHOLE.length)
    expect(data?.turnAgents).toBeUndefined()
    expect(data?.summary).toBe(loaded.detail?.summary)
    expect(h.getFolderConversation).not.toHaveBeenCalled()
  })

  it("exports the conversation without them when they can't be read", async () => {
    h.getReplyStats.mockRejectedValue(new Error("offline"))
    h.sessions.set(ROW_ID, followedSession())

    expect(await exportedTurns()).toEqual(WHOLE)
  })

  it("exports a running turn as far as it has got", async () => {
    h.getTranscriptSnapshot.mockResolvedValue({
      seq: 4,
      turns: [ended("t1"), { turn_id: "t2", attempt: 1 }],
      items: [
        userItem("u1", "t1", "u1"),
        replyItem("r1", "t1", "r1", "completed"),
        userItem("u2", "t2", "u2"),
        replyItem("r2", "t2", "half a reply", "in_progress"),
      ],
      session: {},
    } satisfies TranscriptSnapshot)
    h.sessions.set(
      DRAFT_ID,
      sessionOf({ dbConversationId: ROW_ID, transcript: followed() })
    )

    const turns = await exportedTurnsWhole(DRAFT_ID)
    expect(turns?.map((t) => t.id)).toEqual(["u1", "r1", "u2", "r2"])
    expect(JSON.stringify(turns?.[3])).toContain("half a reply")
    // A draft-started tab has no detail: the row gives the summary.
    expect(h.getFolderConversation).toHaveBeenCalledWith(ROW_ID, {
      tailTurns: 1,
    })
    expect(h.getTranscriptPage).not.toHaveBeenCalled()
  })

  it("starts over once when a cursor went stale", async () => {
    h.getTranscriptPage.mockRejectedValueOnce({ stale: true })
    h.sessions.set(ROW_ID, followedSession())

    expect(await exportedTurns()).toEqual(WHOLE)
    expect(h.getTranscriptSnapshot).toHaveBeenCalledTimes(2)
  })

  it.each([
    [
      "a page",
      () => h.getTranscriptPage.mockRejectedValue(new Error("offline")),
    ],
    [
      "a stale cursor twice",
      () => h.getTranscriptPage.mockRejectedValue({ stale: true }),
    ],
    [
      "a trimmed call",
      () => h.getTranscriptItems.mockRejectedValue(new Error("offline")),
    ],
    ["a trimmed call gone", () => h.getTranscriptItems.mockResolvedValue({})],
  ])("fails, saving nothing, when %s can't be read", async (_, fail) => {
    fail()
    h.sessions.set(ROW_ID, followedSession())

    expect(await exportFails()).toBe(true)
  })
})

describe("useConversationExport: a conversation no connection follows", () => {
  beforeEach(() => {
    vi.clearAllMocks()
    h.sessions.clear()
    h.exportAsMarkdown.mockResolvedValue("saved")
    h.getFolderConversation.mockResolvedValue(detailOf("u1", "r1", "u2", "r2"))
  })

  it("reads the whole record, not the loaded detail without the replies", async () => {
    h.sessions.set(
      ROW_ID,
      sessionOf({
        detail: detailOf("u1", "r1"),
        transcript: { ...followed(), connectionId: null },
      })
    )

    expect(await exportedTurns()).toEqual(["u1", "r1", "u2", "r2"])
    expect(h.getFolderConversation).toHaveBeenCalledWith(ROW_ID)
    expect(h.getTranscriptSnapshot).not.toHaveBeenCalled()
  })

  it("exports the agents the record names", async () => {
    const several = {
      turn_agents: ["claude_code", "claude_code", "codex", "codex"],
      agent_stats: [{ agent_type: "claude_code" }, { agent_type: "codex" }],
    } satisfies Partial<DbConversationDetail>
    h.getFolderConversation.mockResolvedValue({
      ...detailOf("u1", "r1", "u2", "r2"),
      ...several,
    })
    h.sessions.set(ROW_ID, sessionOf({ detail: detailOf("u1", "r1") }))

    expect(await exported()).toMatchObject({
      turnAgents: several.turn_agents,
      agentStats: several.agent_stats,
    })
  })

  it("says that a part of the record is missing", async () => {
    h.getFolderConversation.mockResolvedValue({
      ...detailOf("u2", "r2"),
      turn_agents: ["codex", "codex"],
      incomplete: true,
    })
    h.sessions.set(ROW_ID, sessionOf({ detail: detailOf("u2", "r2") }))

    const data = await exported()
    expect(data?.turns.map((t) => t.blocks)).toEqual([
      [{ type: "text", text: "notice.history_unreadable" }],
      [{ type: "text", text: "u2" }],
      [{ type: "text", text: "r2" }],
    ])
    expect(data?.turnAgents).toEqual(["codex", "codex", "codex"])
  })

  it("fails rather than export an empty file for a part of a chat", async () => {
    h.getFolderConversation.mockResolvedValue(detailOf())
    h.sessions.set(
      ROW_ID,
      sessionOf({ detail: { ...detailOf("u2", "r2"), ...windowAt(2) } })
    )

    expect(await exportFails()).toBe(true)
  })
})
