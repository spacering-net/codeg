/**
 * Extension traces on user messages (plan §7.3 "display", deltas D4, D46).
 *
 * The sender's own echo of a prompt used to be dropped by message id. An echo
 * carrying a rewrite's approved display copy now takes the place of the
 * optimistic copy instead — and only that echo: every other one is dropped
 * exactly as before, without touching the state. A reloaded history finds a
 * rewrite by the send id its turn kept, never by its text.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)

import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type { DbConversationDetail, MessageTurn } from "@/lib/types"
import {
  buildStreamingTurnsFromLiveMessage,
  promptExtensionMarkOf,
  resetConversationRuntimeStore,
  selectTimelineTurns,
  steeredTurnId,
  useConversationRuntimeStore,
  userTurnExtensionFieldsOf,
} from "@/stores/conversation-runtime-store"

const CID = 42

const SENT: MessageTurn = {
  id: "optimistic-1",
  role: "user",
  blocks: [{ type: "text", text: "fix PROJ-142" }],
  timestamp: "2026-12-07T09:00:00.000Z",
}

const REWRITTEN: MessageTurn = {
  ...SENT,
  blocks: [
    { type: "text", text: "fix PROJ-142 (Jira: login fails on Safari)" },
  ],
}

const REWRITE = { sendId: "sr-1", extensions: ["acme.board"] }

let backend: MockTransport

function actions() {
  return useConversationRuntimeStore.getState().actions
}

function session() {
  return useConversationRuntimeStore.getState().byConversationId.get(CID)
}

function timelineTexts(): string[] {
  return selectTimelineTurns(useConversationRuntimeStore.getState(), CID).map(
    ({ turn }) =>
      turn.blocks
        .map((block) => (block.type === "text" ? block.text : ""))
        .join("")
  )
}

function detailWith(turns: MessageTurn[]): DbConversationDetail {
  return {
    summary: {
      id: CID,
      folder_id: 1,
      title: "fix PROJ-142",
      title_locked: false,
      agent_type: "claude_code",
      status: "completed",
      kind: "regular",
      model: null,
      git_branch: null,
      external_id: "sess-1",
      message_count: turns.length,
      child_count: 0,
      created_at: "2026-12-07T09:00:00.000Z",
      updated_at: "2026-12-07T09:00:00.000Z",
      pinned_at: null,
    },
    turns,
    session_stats: null,
  } as DbConversationDetail
}

beforeEach(() => {
  backend = createMockTransport()
  resetConversationRuntimeStore()
})

afterEach(() => {
  resetConversationRuntimeStore()
})

describe("APPEND_VIEWER_USER_TURN", () => {
  it("replaces the optimistic copy with the rewritten display copy by message id", () => {
    actions().appendOptimisticTurn(CID, SENT, SENT.id)

    // The backend's echo: the same message id, the approved display copy.
    actions().appendViewerUserTurn(CID, REWRITTEN, { rewrite: REWRITE })

    const turns = session()?.optimisticTurns ?? []
    expect(turns).toHaveLength(1)
    expect(turns[0].id).toBe(SENT.id)
    expect(turns[0].timestamp).toBe(SENT.timestamp)
    expect(turns[0].blocks).toEqual(REWRITTEN.blocks)
    expect(timelineTexts()).toEqual([
      "fix PROJ-142 (Jira: login fails on Safari)",
    ])

    // Once promoted into the session's own turns, a late echo still lands.
    actions().completeTurn(CID)
    const later: MessageTurn = {
      ...SENT,
      blocks: [{ type: "text", text: "fix PROJ-142, rewritten again" }],
    }
    actions().appendViewerUserTurn(CID, later, { rewrite: REWRITE })
    const local = session()?.localTurns.find((turn) => turn.id === SENT.id)
    expect(local?.blocks).toEqual(later.blocks)

    // A held prompt sent by its handle: its plain echo is what actually went
    // out (the original admitted afresh), so it replaces the copy shown.
    const held: MessageTurn = { ...REWRITTEN, id: "optimistic-held" }
    actions().appendOptimisticTurn(CID, held, held.id)
    const sent: MessageTurn = {
      ...held,
      blocks: [{ type: "text", text: "fix PROJ-142" }],
    }
    actions().appendViewerUserTurn(CID, sent, { replacesCopy: true })
    expect(
      session()?.optimisticTurns.find((turn) => turn.id === held.id)?.blocks
    ).toEqual(sent.blocks)

    // A prompt refused after another client's turn promoted its copy leaves
    // no phantom message behind.
    actions().removeOptimisticTurn(CID, SENT.id, { alsoPromoted: true })
    expect(session()?.localTurns.some((turn) => turn.id === SENT.id)).toBe(
      false
    )
  })

  it("keeps the state unchanged for an echo without a rewrite", () => {
    actions().appendOptimisticTurn(CID, SENT, SENT.id)
    const before = useConversationRuntimeStore.getState()

    // The sender's own echo, as every echo before extensions: dropped, and
    // the state is the very same object (no re-render anywhere).
    actions().appendViewerUserTurn(CID, SENT)
    expect(useConversationRuntimeStore.getState()).toBe(before)
    // Even when its blocks differ (the projection of attachments, say), an
    // echo without a rewrite never replaces what the sender shows.
    actions().appendViewerUserTurn(CID, REWRITTEN)
    expect(useConversationRuntimeStore.getState()).toBe(before)
    expect(session()?.optimisticTurns[0].blocks).toEqual(SENT.blocks)

    // A rewrite already applied changes nothing when it comes again.
    actions().appendViewerUserTurn(CID, REWRITTEN, { rewrite: REWRITE })
    const rewritten = useConversationRuntimeStore.getState()
    expect(rewritten).not.toBe(before)
    actions().appendViewerUserTurn(CID, REWRITTEN, { rewrite: REWRITE })
    actions().appendViewerUserTurn(CID, REWRITTEN)
    expect(useConversationRuntimeStore.getState()).toBe(rewritten)
  })

  it("marks a rewritten prompt with the extensions that rewrote it", () => {
    actions().appendOptimisticTurn(CID, SENT, SENT.id)
    // An unmarked prompt shows nothing.
    expect(promptExtensionMarkOf(session(), SENT)).toBeNull()

    actions().appendViewerUserTurn(CID, REWRITTEN, {
      rewrite: { sendId: "sr-1", extensions: ["acme.board", "dev:acme.guard"] },
    })
    expect(promptExtensionMarkOf(session(), SENT)).toEqual({
      sentBy: null,
      rewrittenBy: ["acme.board", "dev:acme.guard"],
      sendId: "sr-1",
      original: undefined,
    })

    // A viewer, which holds no copy of its own, shows the rewritten prompt
    // with the same mark (whichever of the two events comes first).
    const viewed: MessageTurn = { ...REWRITTEN, id: "optimistic-2" }
    actions().appendViewerUserTurn(CID, viewed, {
      rewrite: { sendId: "sr-2", extensions: ["acme.board"] },
    })
    actions().appendViewerUserTurn(CID, viewed)
    expect(
      session()?.optimisticTurns.filter((turn) => turn.id === viewed.id)
    ).toHaveLength(1)
    expect(promptExtensionMarkOf(session(), viewed)?.rewrittenBy).toEqual([
      "acme.board",
    ])
  })

  it("shows which extension sent a prompt from its origin", () => {
    const fromExtension: MessageTurn = {
      id: "m-ext",
      role: "user",
      blocks: [{ type: "text", text: "triage PROJ-150" }],
      timestamp: "2026-12-07T09:05:00.000Z",
    }
    actions().appendViewerUserTurn(CID, fromExtension, {
      sentBy: "acme.board",
    })
    expect(timelineTexts()).toEqual(["triage PROJ-150"])
    expect(promptExtensionMarkOf(session(), fromExtension)).toEqual({
      sentBy: "acme.board",
      rewrittenBy: null,
      sendId: null,
      original: undefined,
    })

    // Any other prompt carries no origin and shows nothing.
    const typed: MessageTurn = { ...fromExtension, id: "m-user" }
    actions().appendViewerUserTurn(CID, typed)
    expect(promptExtensionMarkOf(session(), typed)).toBeNull()
  })

  it("finds the original of a rewritten prompt by send id after reload", async () => {
    // The reloaded history: the parser kept the send id of the rewritten
    // prompt (its `send-ref` frame survived); the other prompt has none.
    const rewrittenTurn: MessageTurn = {
      id: "turn-1",
      role: "user",
      blocks: [{ type: "text", text: "fix PROJ-142 (Jira: login fails)" }],
      timestamp: "2026-12-07T09:00:00.000Z",
      send_id: "sr-1",
    }
    const plainTurn: MessageTurn = {
      id: "turn-3",
      role: "user",
      // Same text as the original, on purpose: nothing is matched by text.
      blocks: [{ type: "text", text: "fix PROJ-142" }],
      timestamp: "2026-12-07T09:10:00.000Z",
    }
    const lostTurn: MessageTurn = {
      id: "turn-5",
      role: "user",
      blocks: [{ type: "text", text: "deploy it" }],
      timestamp: "2026-12-07T09:20:00.000Z",
      send_id: "sr-gone",
    }
    backend.answer(
      "get_folder_conversation",
      detailWith([rewrittenTurn, plainTurn, lostTurn])
    )
    backend.answer(
      "acp_get_prompt_original",
      (args: Record<string, unknown>) =>
        args.sendId === "sr-1"
          ? { original: "fix PROJ-142", extensions: ["acme.board"] }
          : null
    )
    await actions().refetchDetail(CID)
    expect(session()?.detail?.turns.map((turn) => turn.send_id)).toEqual([
      "sr-1",
      undefined,
      "sr-gone",
    ])
    // Not known yet: no mark is guessed.
    expect(promptExtensionMarkOf(session(), rewrittenTurn)).toBeNull()

    await actions().loadPromptOriginal(CID, "sr-1")
    await actions().loadPromptOriginal(CID, "sr-gone")
    expect(
      backend.callsTo("acp_get_prompt_original").map((call) => call.args)
    ).toEqual([
      { conversationId: CID, sendId: "sr-1" },
      { conversationId: CID, sendId: "sr-gone" },
    ])

    expect(promptExtensionMarkOf(session(), rewrittenTurn)).toEqual({
      sentBy: null,
      rewrittenBy: ["acme.board"],
      sendId: "sr-1",
      original: "fix PROJ-142",
    })
    // No send id, and a send id Codeg holds nothing for: no mark.
    expect(promptExtensionMarkOf(session(), plainTurn)).toBeNull()
    expect(promptExtensionMarkOf(session(), lostTurn)).toBeNull()

    // Asked once: the answer is kept.
    await actions().loadPromptOriginal(CID, "sr-1")
    expect(backend.callsTo("acp_get_prompt_original")).toHaveLength(2)
  })

  it("reads a user turn's send id and appended text from its persisted copy first", () => {
    const persisted: MessageTurn = {
      id: "m-7",
      role: "user",
      blocks: [{ type: "text", text: "fix PROJ-142" }],
      timestamp: "2026-12-07T09:00:00.000Z",
      send_id: "sr-7",
      extension_appended: [{ extension: "acme.board", text: "Jira: P1" }],
    }
    // A same-id copy without them, as a viewer that joined mid-turn holds.
    const optimistic: MessageTurn = {
      id: "m-7",
      role: "user",
      blocks: [{ type: "text", text: "fix PROJ-142" }],
      timestamp: "2026-12-07T09:00:01.000Z",
    }
    const held = {
      detail: detailWith([persisted]),
      localTurns: [],
      optimisticTurns: [optimistic],
    }
    expect(userTurnExtensionFieldsOf(held, "m-7")).toEqual({
      sendId: "sr-7",
      appended: persisted.extension_appended,
    })

    // Only a live copy: what it has.
    expect(
      userTurnExtensionFieldsOf(
        { detail: null, localTurns: [], optimisticTurns: [optimistic] },
        "m-7"
      )
    ).toEqual({ sendId: null, appended: undefined })
    expect(userTurnExtensionFieldsOf(undefined, "m-7")).toEqual({
      sendId: null,
      appended: undefined,
    })
  })
})

describe("SET_STEER_REWRITE", () => {
  it("marks a steered message an extension rewrote, with its original", () => {
    actions().appendOptimisticTurn(CID, SENT, SENT.id)
    // The steered message is the live user turn its note names.
    const turns = buildStreamingTurnsFromLiveMessage(CID, {
      id: "lm-steer",
      role: "assistant",
      startedAt: 0,
      content: [
        { type: "text", text: "working on it" },
        {
          type: "steering",
          id: "note-1",
          text: "please use the v2 API",
          createdAt: "2026-12-07T09:00:05.000Z",
        },
      ],
    }).turns
    const steeredId = turns.find((turn) => turn.role === "user")?.id ?? ""
    expect(steeredId).toBe(steeredTurnId(CID, "note-1"))
    expect(promptExtensionMarkOf(session(), { id: steeredId })).toBeNull()

    actions().noteSteerRewrite(CID, "note-1", {
      send_id: "sr-steer",
      extensions: ["acme.tone"],
      original: "use v2",
    })
    // The note carries its original: nothing to ask the backend for.
    expect(promptExtensionMarkOf(session(), { id: steeredId })).toEqual({
      sentBy: null,
      rewrittenBy: ["acme.tone"],
      sendId: "sr-steer",
      original: "use v2",
    })

    // The same mark again changes nothing.
    const before = useConversationRuntimeStore.getState()
    actions().noteSteerRewrite(CID, "note-1", {
      send_id: "sr-steer",
      extensions: ["acme.tone"],
      original: "use v2",
    })
    expect(useConversationRuntimeStore.getState()).toBe(before)
  })

  it("keeps a rewritten steer's mark on its persisted copy after the turn ends", async () => {
    const steer = "please use the v2 API"
    const userTurn = (id: string, timestamp: string): MessageTurn => ({
      id,
      role: "user",
      blocks: [{ type: "text", text: steer }],
      timestamp,
    })
    // The same words sent before the steer: never its copy.
    const earlier = userTurn("turn-1", "2026-12-07T09:00:00.000Z")
    backend.answer("get_folder_conversation", detailWith([earlier]))
    await actions().refetchDetail(CID)

    actions().noteSteerRewrite(
      CID,
      "note-1",
      { send_id: "sr-steer", extensions: ["acme.tone"], original: "use v2" },
      { text: steer, blocks: null, createdAt: "2026-12-07T09:00:05.000Z" }
    )

    // The turn ended; the history now holds the steer's persisted copy. The
    // load cleared the send id its frame carried (a steer keeps no stored
    // rewrite, deltas D84), and the same words come again later.
    const copy = userTurn("turn-3", "2026-12-07T09:00:05.020Z")
    const later = userTurn("turn-5", "2026-12-07T09:10:00.000Z")
    backend.answer(
      "get_folder_conversation",
      detailWith([earlier, copy, later])
    )
    await actions().refetchDetail(CID)

    const markOf = (id: string) =>
      promptExtensionMarkOf(session(), {
        id,
        send_id: userTurnExtensionFieldsOf(session(), id).sendId,
      })
    expect(markOf("turn-3")).toEqual({
      sentBy: null,
      rewrittenBy: ["acme.tone"],
      sendId: "sr-steer",
      original: "use v2",
    })
    expect(markOf("turn-1")).toBeNull()
    expect(markOf("turn-5")).toBeNull()
    // The note carried its original: nothing is asked of the backend.
    expect(backend.callsTo("acp_get_prompt_original")).toHaveLength(0)
  })

  it("pairs nothing for a steer whose send instant is unreadable", async () => {
    backend.answer(
      "get_folder_conversation",
      detailWith([
        {
          id: "turn-1",
          role: "user",
          blocks: [{ type: "text", text: "stop" }],
          timestamp: "2026-12-07T09:00:00.000Z",
        },
      ])
    )
    await actions().refetchDetail(CID)
    actions().noteSteerRewrite(
      CID,
      "note-2",
      { send_id: "sr-x", extensions: ["acme.tone"], original: "halt" },
      { text: "stop", createdAt: "not a time" }
    )
    await actions().refetchDetail(CID)
    expect(userTurnExtensionFieldsOf(session(), "turn-1").sendId).toBeNull()
  })
})
