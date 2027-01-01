/**
 * A conversation that went on with another agent: every row is drawn as its
 * own agent's, whichever one the conversation is on, and only what the current
 * session holds can be forked from or edited.
 *
 * Renders the real `MessageListView` against the runtime store, with the
 * virtual list replaced by a plain one and the reply's parts by what they read
 * of their row.
 */
import { act, cleanup, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { AdaptedContentPart } from "@/lib/adapters/ai-elements-adapter"
import { rememberAdvertisedCommands } from "@/lib/advertised-commands-store"
import type { Item, MoveMethod } from "@/lib/agent-contract"
import { rememberModelLabels } from "@/lib/model-label-store"
import type { AgentType, AvailableCommandInfo } from "@/lib/types"
import { resetConversationRuntimeStore } from "@/stores/conversation-runtime-store"
import {
  fixtureTranscript,
  replyItem,
  runtimeSession,
  seedRuntimeSessions,
  userItem,
} from "./__fixtures__/runtime-session"
import type { ThreadRenderItem } from "./message-list-view"
import type { SessionViewerRequest } from "./session-viewer-host-context"

const viewer = vi.hoisted(() => ({
  open: vi.fn<(request: SessionViewerRequest) => void>(),
}))

vi.mock("@/hooks/use-web-link", () => ({ useWebLinkDown: () => false }))
// No assistants' roster read here: whether a reply can be checked (10.3)
// is not what this file is about.
vi.mock("@/stores/personal-agent-roster-store", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/stores/personal-agent-roster-store")
  >()),
  useRoster: () => null,
}))
vi.mock("@/lib/api", () => ({
  getFolderConversation: vi.fn(() => new Promise(() => {})),
  readFileBase64: vi.fn(),
  readWorkspaceFileBase64: vi.fn(),
}))
vi.mock("@/lib/api/reply-stats", () => ({
  getReplyStats: vi.fn(() => new Promise(() => {})),
}))
vi.mock("@/hooks/use-agent-skills", () => {
  const none: never[] = []
  return { useAgentSkills: () => none }
})
vi.mock("@/components/message/virtualized-message-thread", () => ({
  VirtualizedMessageThread: ({
    items,
    getItemKey,
    renderItem,
  }: {
    items: ThreadRenderItem[]
    getItemKey: (item: ThreadRenderItem, index: number) => string
    renderItem: (item: ThreadRenderItem, index: number) => ReactNode
  }) => (
    <>
      {items.map((item, index) => (
        <div
          key={getItemKey(item, index)}
          data-row={item.kind === "turn" ? item.group.id : item.kind}
        >
          {renderItem(item, index)}
        </div>
      ))}
    </>
  ),
}))
vi.mock("@/components/ai-elements/message-thread", () => ({
  MessageThread: ({ children }: { children: ReactNode }) => (
    <div>{children}</div>
  ),
  MessageThreadScrollButton: () => null,
}))
vi.mock("use-stick-to-bottom", () => ({
  useStickToBottomContext: () => ({ scrollToBottom: () => {} }),
}))
vi.mock("@/components/chat/agent-plan-overlay", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/components/chat/agent-plan-overlay")
  >()),
  AgentPlanOverlay: () => null,
}))
vi.mock("@/components/chat/sub-agent-overlay", () => ({
  SubAgentOverlay: () => null,
}))
vi.mock("@/components/message/session-viewer-host", async () => {
  const { SessionViewerHostContext } =
    await import("./session-viewer-host-context")
  return {
    SessionViewerHost: ({ children }: { children: ReactNode }) => (
      <SessionViewerHostContext.Provider value={viewer}>
        {children}
      </SessionViewerHostContext.Provider>
    ),
  }
})
vi.mock("@/components/message/selection-action-bubble", () => ({
  SelectionActionBubble: () => null,
}))
vi.mock("@/components/message/segment-boundary-part", () => ({
  SegmentBoundaryPart: () => <hr />,
}))
vi.mock("@/components/message/completed-turn-content", async () => {
  const { useState } = await import("react")
  const { useAgentCallModel } = await import("./use-agent-call-model")
  type Call = Extract<AdaptedContentPart, { type: "tool-call" }>
  function SubAgent({ part }: { part: Call }) {
    const { openChildSession } = useAgentCallModel(part)
    return openChildSession ? (
      <button type="button" onClick={openChildSession}>
        open {part.toolCallId}
      </button>
    ) : null
  }
  function CompletedTurnContent({ parts }: { parts: AdaptedContentPart[] }) {
    const [open, setOpen] = useState(false)
    return (
      <div>
        <button type="button" onClick={() => setOpen(true)}>
          {open ? "unfolded" : "folded"}
        </button>
        {parts
          .filter((part): part is Call => part.type === "tool-call")
          .map((part) => (
            <SubAgent key={part.toolCallId} part={part} />
          ))}
      </div>
    )
  }
  return { CompletedTurnContent }
})
vi.mock("@/components/message/turn-stats", async () => {
  const { useModelLabel } = await import("./model-label-context")
  function TurnStats({ onForkFromHere }: { onForkFromHere?: () => void }) {
    const modelLabel = useModelLabel()
    return (
      <div>
        <output>{modelLabel("default")}</output>
        {onForkFromHere ? (
          <button type="button" onClick={onForkFromHere}>
            fork
          </button>
        ) : null}
      </div>
    )
  }
  return { TurnStats }
})
vi.mock("@/hooks/use-appearance", () => ({
  useChatAnimationsEnabled: () => false,
}))
vi.mock("@/contexts/workspace-context", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/contexts/workspace-context")>()),
  useWorkspaceActions: () => ({ openFilePreview: vi.fn() }),
}))
vi.mock("@/lib/browser/use-page-handoff-name", () => ({
  usePageHandoffName: () => "page",
}))

import { MessageListView } from "./message-list-view"

const CID = 47
const FOLDER = "/ws"
const ASK = "/review and /imagine"

const command = (name: string): AvailableCommandInfo => ({
  name,
  description: "",
})

function nameModel(agent: AgentType, name: string) {
  rememberModelLabels(agent, [
    {
      id: "model",
      name: "Model",
      kind: {
        type: "select",
        current_value: "default",
        options: [{ value: "default", name }],
        groups: [],
      },
    },
  ])
}

const move = (
  id: string,
  from: string,
  to: string,
  method: MoveMethod
): Item => ({
  id,
  status: "completed",
  type: "segment_boundary",
  from_instance: from,
  to_instance: to,
  method,
  reason: "manual",
})

/** A turn whose reply started a sub-agent that kept a session of its own. */
function turn(label: string, n: number): Item[] {
  const turnId = `t${n}`
  return [
    { ...userItem(`${label}:u${n}`, turnId, ASK), op_id: `op-${n}` } as Item,
    {
      id: `${label}:call${n}`,
      turn_id: turnId,
      status: "completed",
      type: "tool_call",
      name: "Task",
      canonical: "subagent",
      input: { description: "look" },
      subagent_ref: `${label}:child${n}`,
    },
    {
      id: `${label}:child${n}`,
      turn_id: turnId,
      status: "completed",
      type: "subagent",
      child_session_id: `session-${n}`,
    },
    replyItem(`${label}:a${n}`, turnId, "Done.", "completed"),
  ]
}

/** A turn typed in the agent's own terminal. */
function typed(label: string, n: number): Item[] {
  const [message, ...reply] = turn(label, n)
  return [{ ...message, op_id: undefined } as Item, ...reply]
}

/** Claude Code, then Grok, then Claude Code again in the session it had. */
function seed(items?: Item[]) {
  const transcript = fixtureTranscript(
    [1, 2, 3, 4, 5].map((n) => ({
      turn_id: `t${n}`,
      attempt: 1,
      stop_reason: "end_turn" as const,
    })),
    items ?? [
      ...turn("s0", 1),
      move("m1", "claude_code@work", "grok@home", "fresh_with_handoff"),
      ...turn("s1", 2),
      move("m2", "grok@home", "claude_code@work", "resume_with_handoff"),
      ...turn("s2", 3),
      ...turn("s2", 4),
    ]
  )
  transcript.session = { instance: "claude_code@work" }
  seedRuntimeSessions(runtimeSession(CID, { transcript }))
  return transcript
}

const onFork = vi.fn<(turnId: string | null) => void>()
const onEdit = vi.fn<(turnId: string, text: string) => Promise<boolean>>(
  async () => true
)

function view(agentType: AgentType) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MessageListView
        conversationId={CID}
        imageRoot={FOLDER}
        agentType={agentType}
        availableCommands={[command("review")]}
        connStatus="connected"
        onForkFromTurn={onFork}
        onEditUserTurn={onEdit}
      />
    </NextIntlClientProvider>
  )
}

const texts = (selector: string) =>
  [...document.querySelectorAll(selector)].map((el) => el.textContent)
/** The rows that hold a button named `name`. */
const rowsWith = (name: string) =>
  screen
    .queryAllByRole("button", { name })
    .map((button) => button.closest("[data-row]")?.getAttribute("data-row"))

beforeEach(() => {
  localStorage.clear()
  resetConversationRuntimeStore()
  nameModel("claude_code", "Opus")
  nameModel("grok", "Grok 5")
  rememberAdvertisedCommands("grok", FOLDER, [command("imagine")])
  vi.clearAllMocks()
})
afterEach(cleanup)

describe("MessageListView: a reply that waited for the agents it started", () => {
  const report = (n: number): Item => ({
    id: `report${n}`,
    turn_id: `t${n}`,
    status: "completed",
    type: "user_message",
    source: "collab",
    op_id: `cd-${n}`,
    content: [
      {
        type: "text",
        text: '<agent-report from="ui" agent_type="codex" status="completed">\nBuilt.\n</agent-report>',
      },
    ],
  })
  const drawn = () =>
    [...document.querySelectorAll("[data-row]")].map((row) =>
      row.getAttribute("data-row")
    )

  it("goes on in its own row, with one footer, whenever a report comes in", async () => {
    const before = seed(turn("s0", 1))
    const { rerender } = render(view("claude_code"))
    const user = userEvent.setup()
    await user.click(screen.getByRole("button", { name: "folded" }))

    const after = fixtureTranscript(before.turns, [
      ...before.items,
      report(2),
      replyItem("s0:a2", "t2", "It is built.", "completed"),
      report(3),
      replyItem("s0:a3", "t3", "The docs too.", "completed"),
    ])
    after.session = before.session
    act(() => seedRuntimeSessions(runtimeSession(CID, { transcript: after })))
    rerender(view("claude_code"))
    expect(drawn()).toEqual(["s0:u1", "s0:call1"])
    expect(screen.getByRole("button", { name: "unfolded" })).toBeInTheDocument()
    expect(texts("output")).toEqual(["Opus"])
    // Forked from where it ends.
    await user.click(screen.getByRole("button", { name: "fork" }))
    expect(onFork).toHaveBeenCalledExactlyOnceWith("t3")
  })
})

describe("MessageListView: a transcript with several agents", () => {
  it("names each reply's model and badges each message as its own agent does", () => {
    seed()
    render(view("claude_code"))
    expect(texts("output")).toEqual(["Opus", "Grok 5", "Opus", "Opus"])
    // The same words, sent to both: a command only where it is one.
    expect(texts("[data-reference-badge]")).toEqual([
      "review",
      "imagine",
      "review",
      "review",
    ])
  })

  it("opens a sub-agent's session as the agent's that started it", async () => {
    seed()
    render(view("claude_code"))
    const user = userEvent.setup()
    await user.click(screen.getByRole("button", { name: "open s1:call2" }))
    expect(viewer.open).toHaveBeenLastCalledWith(
      expect.objectContaining({
        sessionId: "session-2",
        agentType: "grok",
        instance: "grok@home",
      })
    )
    await user.click(screen.getByRole("button", { name: "open s2:call3" }))
    expect(viewer.open).toHaveBeenLastCalledWith(
      expect.objectContaining({
        sessionId: "session-3",
        agentType: "claude_code",
        instance: "claude_code@work",
      })
    )
  })

  it("forks and edits only in the session it is in, not the message it began with", () => {
    seed()
    render(view("claude_code"))
    expect(rowsWith("fork")).toEqual(["s2:call3", "s2:call4"])
    expect(rowsWith("Edit message")).toEqual(["s2:u4"])
  })

  it("does so only after the message that told the agent what came before", () => {
    seed([
      ...turn("s0", 1),
      move("m1", "claude_code@work", "grok@home", "fresh_with_handoff"),
      ...turn("s1", 2),
      move("m2", "grok@home", "claude_code@work", "resume_with_handoff"),
      ...typed("s2", 3),
      ...turn("s2", 4),
      ...turn("s2", 5),
    ])
    render(view("claude_code"))
    expect(rowsWith("fork")).toEqual(["s2:call4", "s2:call5"])
    expect(rowsWith("Edit message")).toEqual(["s2:u5"])
  })

  it("does so with the conversation's beginning not loaded", () => {
    const transcript = seed()
    seedRuntimeSessions(
      runtimeSession(CID, {
        transcript: {
          ...transcript,
          older: { before: 8, prefix_hash: "0", user_messages: 8 },
        },
      })
    )
    render(view("claude_code"))
    expect(rowsWith("Edit message")).toEqual(["s2:u4"])
  })

  it("keeps everything in reach when the session goes on elsewhere", () => {
    seed([
      ...turn("s0", 1),
      move("m1", "claude_code", "claude_code@work", "resume_in_group"),
      ...turn("s0", 2),
      ...turn("s0", 3),
      ...turn("s0", 4),
    ])
    render(view("claude_code"))
    expect(rowsWith("fork")).toHaveLength(4)
    expect(rowsWith("Edit message")).toEqual(["s0:u2", "s0:u3", "s0:u4"])
  })

  it("leaves the rows as they are when it goes on with another agent", async () => {
    const before = seed(turn("s0", 1))
    before.session = { instance: "claude_code@work" }
    const { rerender } = render(view("claude_code"))
    const user = userEvent.setup()
    await user.click(screen.getByRole("button", { name: "folded" }))

    const after = fixtureTranscript(before.turns, [
      ...before.items,
      move("m1", "claude_code@work", "grok@home", "fresh_with_handoff"),
    ])
    after.session = { instance: "grok@home" }
    act(() => seedRuntimeSessions(runtimeSession(CID, { transcript: after })))
    rerender(view("grok"))
    expect(screen.getByRole("button", { name: "unfolded" })).toBeInTheDocument()
    expect(texts("output")).toEqual(["Opus"])
  })

  it("shows the switch with the message that makes it, in the same place as after it", () => {
    const before = seed(turn("s0", 1))
    before.session = { instance: "claude_code@work" }
    const sent = {
      id: "op-2",
      role: "user" as const,
      blocks: [{ type: "text" as const, text: ASK }],
      timestamp: "",
      coming: {
        from: "claude_code@work",
        to: "grok@home",
        method: "fresh_with_handoff" as const,
        model: null,
      },
    }
    seedRuntimeSessions(
      runtimeSession(CID, { transcript: before, optimisticTurns: [sent] })
    )
    const { rerender } = render(view("claude_code"))
    const rows = () =>
      [...document.querySelectorAll("[data-row]")].map((row) => [
        row.getAttribute("data-row"),
        row.querySelector("hr") !== null,
      ])
    expect(rows()).toEqual([
      ["s0:u1", false],
      ["s0:call1", false],
      ["optimistic:op-2:switch", true],
      ["optimistic:op-2", false],
    ])
    // Its command is one of the agent it is for.
    expect(texts("[data-reference-badge]")).toEqual(["review", "imagine"])

    const after = fixtureTranscript(before.turns, [
      ...before.items,
      move("m1", "claude_code@work", "grok@home", "fresh_with_handoff"),
    ])
    after.session = { instance: "grok@home" }
    act(() =>
      seedRuntimeSessions(
        runtimeSession(CID, { transcript: after, optimisticTurns: [sent] })
      )
    )
    rerender(view("grok"))
    expect(rows()).toEqual([
      ["s0:u1", false],
      ["s0:call1", false],
      ["m1", true],
      ["optimistic:op-2", false],
    ])
  })
})
