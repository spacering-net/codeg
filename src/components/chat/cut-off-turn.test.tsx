/**
 * "Continue" under a turn that Codeg's closing cut off: when it is offered,
 * and that one click sends the message once.
 */
import { act, cleanup, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import {
  CONVERSATION_CHANGED_EVENT,
  type DbConversationSummary,
} from "@/lib/types"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"

import {
  CutOffTurn,
  useContinueCutOff,
  type ContinueCutOffOptions,
} from "./cut-off-turn"

const events = vi.hoisted(() => ({
  handlers: new Map<string, Set<(payload: unknown) => void>>(),
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: (event: string, handler: (payload: unknown) => void) => {
    const handlers =
      events.handlers.get(event) ?? new Set<(payload: unknown) => void>()
    events.handlers.set(event, handlers.add(handler))
    return Promise.resolve(() => handlers.delete(handler))
  },
  onTransportReconnect: () => null,
}))

const ROW: DbConversationSummary = {
  id: 7,
  folder_id: 3,
  title: "Fix the flaky test",
  title_locked: false,
  agent_type: "claude_code",
  status: "completed",
  kind: "regular",
  model: null,
  git_branch: null,
  external_id: "s-1",
  message_count: 4,
  child_count: 0,
  created_at: "2026-12-20T00:00:00Z",
  updated_at: "2026-12-20T00:00:00Z",
  pinned_at: null,
  cut_off_at: "2026-12-20T00:00:00Z",
}

const connect = vi.fn()
const send = vi.fn()

/** Connected and ready, with nothing in the way. */
const READY: ContinueCutOffOptions = {
  conversationId: ROW.id,
  loadedRow: ROW,
  agentType: "claude_code",
  sessionId: "s-1",
  conn: { status: "connected", isViewer: false },
  ready: true,
  held: false,
  connect,
  send,
}
const DOWN = {
  conn: { status: "disconnected", isViewer: false },
  ready: false,
} as const
const CONNECTING = {
  conn: { status: "connecting", isViewer: false },
  ready: false,
} as const

function Offer(options: ContinueCutOffOptions) {
  const offered = useContinueCutOff(options)
  return offered ? <CutOffTurn {...offered} /> : null
}

const offer = (over: Partial<ContinueCutOffOptions> = {}) => (
  <NextIntlClientProvider locale="en" messages={enMessages}>
    <Offer {...READY} {...over} />
  </NextIntlClientProvider>
)
const line = () => screen.queryByTestId("cut-off-turn")
const press = () =>
  userEvent.click(screen.getByRole("button", { name: "Continue" }))

beforeEach(() => {
  events.handlers.clear()
  connect.mockReset()
  send.mockReset()
  resetAppWorkspaceStore()
  useAppWorkspaceStore.setState({ conversations: [ROW] })
})
afterEach(cleanup)

describe("going on with a turn that Codeg's closing cut off", () => {
  it("says what happened, and sends the message on the click only", async () => {
    render(offer())
    expect(line()).toHaveTextContent(
      "Codeg closed before this turn was finished."
    )
    expect(send).not.toHaveBeenCalled()
    await press()
    expect(connect).not.toHaveBeenCalled()
    expect(send).toHaveBeenCalledTimes(1)
    const text = expect.stringMatching(/^Codeg was restarted .* ask again\.$/)
    expect(send).toHaveBeenCalledWith({
      blocks: [{ type: "text", text }],
      displayText: text,
    })
  })

  it.each<[string, Partial<ContinueCutOffOptions>]>([
    [
      "while it runs",
      { conn: { status: "prompting", isViewer: false }, ready: false },
    ],
    ["while it connects", CONNECTING],
    ["before the connection takes messages", { ready: false }],
    ["with queued messages about to go out", { held: true }],
    ["for a viewer", { conn: { status: "connected", isViewer: true } }],
    ["for an agent that can't resume a session", { agentType: "cline" }],
    ["without a session to go on in", { sessionId: undefined }],
    ["in a draft", { conversationId: null, loadedRow: null }],
  ])("isn't offered %s", (_when, over) => {
    render(offer(over))
    expect(line()).toBeNull()
  })

  const TESTS = { kind: "shell", name: "pnpm test" } as const
  const SEARCH = { kind: "agent", name: "Look for callers" } as const
  const sentText = () => send.mock.calls[0][0].displayText as string

  it("names the tasks that ended with Codeg behind a finished turn", async () => {
    const row: DbConversationSummary = {
      ...ROW,
      status: "pending_review",
      background_work: [SEARCH, TESTS],
    }
    useAppWorkspaceStore.setState({ conversations: [row] })
    render(offer({ loadedRow: row }))
    expect(line()).toHaveTextContent(
      "2 background tasks were still running when Codeg closed."
    )
    await press()
    expect(sentText()).toContain("- Look for callers\n- pnpm test")
    expect(sentText()).not.toContain("the last turn was cut off")
  })

  it("names them with a turn that was cut off too", async () => {
    const row: DbConversationSummary = {
      ...ROW,
      status: "cancelled",
      background_work: [TESTS],
    }
    useAppWorkspaceStore.setState({ conversations: [row] })
    render(offer({ loadedRow: row }))
    expect(line()).toHaveTextContent(
      "Codeg closed before this turn was finished."
    )
    await press()
    expect(sentText()).toContain("the last turn was cut off")
    expect(sentText()).toMatch(/- pnpm test$/)
  })

  it("doesn't call a turn that failed cut off for what it left running", async () => {
    const row: DbConversationSummary = {
      ...ROW,
      status: "cancelled",
      turn_failed: true,
      background_work: [TESTS],
    }
    useAppWorkspaceStore.setState({ conversations: [row] })
    render(offer({ loadedRow: row }))
    expect(line()).toHaveTextContent(
      "A background task was still running when Codeg closed."
    )
    await press()
    expect(sentText()).toContain("- pnpm test")
    expect(sentText()).not.toContain("the last turn was cut off")
  })

  it("connects first when it has to, and sends once it can", async () => {
    const view = render(offer(DOWN))
    await press()
    expect(connect).toHaveBeenCalledTimes(1)
    expect(send).not.toHaveBeenCalled()
    view.rerender(offer(CONNECTING))
    view.rerender(offer({ ready: false }))
    expect(line()).toBeNull()
    expect(send).not.toHaveBeenCalled()
    view.rerender(offer())
    expect(send).toHaveBeenCalledTimes(1)
    view.rerender(offer({ send: (draft) => send(draft) }))
    expect(send).toHaveBeenCalledTimes(1)
  })

  it("sends nothing later when the connection didn't come up", async () => {
    const view = render(offer(DOWN))
    await press()
    view.rerender(offer(CONNECTING))
    view.rerender(
      offer({ conn: { status: "error", isViewer: false }, ready: false })
    )
    expect(line()).not.toBeNull()
    view.rerender(offer(CONNECTING))
    view.rerender(offer())
    expect(send).not.toHaveBeenCalled()
  })

  it("sends nothing when it was continued while this one connected", async () => {
    const view = render(offer(DOWN))
    await press()
    view.rerender(offer(CONNECTING))
    act(() =>
      useAppWorkspaceStore
        .getState()
        .applyConversationUpsert({ ...ROW, cut_off_at: null })
    )
    view.rerender(offer())
    expect(send).not.toHaveBeenCalled()
  })

  it("is gone after an ordinary message", () => {
    render(offer())
    expect(line()).not.toBeNull()
    // The row as the backend sends it once a message went out.
    act(() =>
      useAppWorkspaceStore
        .getState()
        .applyConversationUpsert({ ...ROW, cut_off_at: null })
    )
    expect(line()).toBeNull()
  })

  it("is gone after an ordinary message to one the list doesn't carry", () => {
    useAppWorkspaceStore.setState({ conversations: [] })
    render(offer())
    expect(line()).not.toBeNull()
    const tell = (summary: DbConversationSummary) =>
      act(() =>
        events.handlers
          .get(CONVERSATION_CHANGED_EVENT)
          ?.forEach((handler) => handler({ kind: "upsert", summary }))
      )
    tell({ ...ROW, id: 8, cut_off_at: null })
    expect(line()).not.toBeNull()
    tell({ ...ROW, cut_off_at: null })
    expect(line()).toBeNull()
  })
})
