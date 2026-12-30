import { act, cleanup, renderHook, waitFor } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type {
  AgentSwitchOptions,
  ConversationSource,
} from "@/lib/agent-contract"
import {
  getAgentSwitchOptions,
  getConversationSource,
  settleAgentSwitch,
  switchSource,
} from "@/lib/api/conversation-source"
import { CONVERSATION_SOURCE_CHANGED_EVENT } from "@/lib/api/sources"
import { subscribe } from "@/lib/platform"
import type { AgentType } from "@/lib/types"
import { resetConversationSourcesForTest } from "@/stores/conversation-source-store"

import { useConversationAgents } from "./use-conversation-agents"

vi.mock("@/lib/api/conversation-source", () => ({
  getAgentSwitchOptions: vi.fn(),
  getConversationSource: vi.fn(),
  settleAgentSwitch: vi.fn(),
  switchSource: vi.fn(),
}))
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn(),
  onTransportReconnect: () => null,
}))

const reads = vi.mocked(getConversationSource)
const switches = vi.mocked(switchSource)
const handlers = new Map<string, (payload: unknown) => void>()

const PI = {
  agent: "pi",
  instance: "pi",
  carried: "recent",
  start: { mode: "ask", options: { effort: "low" } },
  model: "opus",
} as const
const options: AgentSwitchOptions = {
  agents: [{ agent: "claude_code", instance: "claude_code" }, PI],
}

function on(
  instance: string,
  more: Partial<ConversationSource> = {}
): ConversationSource {
  return { conversation_id: 5, instance, ...more }
}

beforeEach(() => {
  vi.clearAllMocks()
  resetConversationSourcesForTest()
  handlers.clear()
  vi.mocked(subscribe).mockImplementation(async (event, handler) => {
    handlers.set(event, handler as (payload: unknown) => void)
    return () => handlers.delete(event)
  })
  reads.mockResolvedValue(on("codex"))
  vi.mocked(getAgentSwitchOptions).mockResolvedValue(options)
  switches.mockImplementation(async ({ to, model, start }) => {
    const next = { instance: to, model, start }
    return on("codex", to === "codex" ? {} : { next })
  })
})
afterEach(() => cleanup())

/** A surface with the conversation, whose row names `row`. */
async function surface(id: number | null = 5, row: AgentType = "codex") {
  const view = renderHook(() => useConversationAgents(id, row))
  await act(async () => {})
  return view
}

describe("useConversationAgents", () => {
  it("has one agent in a draft, the one picked there", async () => {
    const { result } = await surface(null, "claude_code")
    expect(result.current).toMatchObject({
      composerAgent: "claude_code",
      sessionAgent: "claude_code",
      pending: null,
      options: null,
    })
    await expect(result.current.pick({ agent: "pi" })).resolves.toEqual({
      type: "replaced",
    })
    expect(switches).not.toHaveBeenCalled()
  })

  it("goes by the row until the conversation is read, then by what it runs on", async () => {
    // It waits for its next message at another agent than the row's.
    reads.mockResolvedValue(on("pi@work"))
    const view = renderHook(() => useConversationAgents(5, "codex"))
    expect(view.result.current.composerAgent).toBe("codex")
    await waitFor(() => expect(view.result.current.sessionAgent).toBe("pi"))
    expect(view.result.current).toMatchObject({
      composerAgent: "pi",
      pending: null,
    })
  })

  it("shows a pick at once, on every surface", async () => {
    const [tab, card] = [await surface(), await surface()]
    let answer = () => {}
    switches.mockReturnValue(
      new Promise((resolve) => {
        answer = () => resolve(on("codex", { next: { instance: "pi" } }))
      })
    )
    act(() => void tab.result.current.pick({ agent: "pi" }))
    for (const { result } of [tab, card]) {
      expect(result.current).toMatchObject({
        composerAgent: "pi",
        sessionAgent: "codex",
        pending: { agent: "pi", saving: true, model: null, start: null },
      })
    }
    await waitFor(() => expect(switches).toHaveBeenCalled())
    await act(async () => answer())
    for (const { result } of [tab, card]) {
      expect(result.current).toMatchObject({
        composerAgent: "pi",
        pending: { instance: "pi", saving: false, option: PI },
      })
    }
  })

  it("shows one made in another window, and reads what it begins with", async () => {
    const { result } = await surface()
    expect(getAgentSwitchOptions).not.toHaveBeenCalled()
    reads.mockResolvedValue(
      on("codex", { next: { instance: "pi", start: { mode: "all" } } })
    )
    await act(async () =>
      handlers.get(CONVERSATION_SOURCE_CHANGED_EVENT)?.({ conversation_id: 5 })
    )
    await waitFor(() => expect(result.current.pending?.option).toEqual(PI))
    // Only what the user set is said to be set.
    expect(result.current.pending?.start).toEqual({ mode: "all" })
  })

  it("isn't pending any more once the conversation has gone there", async () => {
    reads.mockResolvedValue(on("codex", { next: { instance: "pi" } }))
    const { result } = await surface()
    expect(result.current.pending?.agent).toBe("pi")
    reads.mockResolvedValue(on("pi"))
    await act(async () =>
      handlers.get(CONVERSATION_SOURCE_CHANGED_EVENT)?.({ conversation_id: 5 })
    )
    expect(result.current).toMatchObject({
      composerAgent: "pi",
      sessionAgent: "pi",
      pending: null,
    })
  })

  it("takes the pick back with a click on the agent in use", async () => {
    reads.mockResolvedValue(on("codex", { next: { instance: "pi" } }))
    const { result } = await surface()
    await act(async () => {
      await result.current.pick({ agent: "codex" })
    })
    expect(switches.mock.calls[0]?.[0].to).toBe("codex")
    expect(result.current).toMatchObject({
      composerAgent: "codex",
      pending: null,
    })
  })

  it("is on the agent before again when the pick is refused", async () => {
    const { result } = await surface()
    const error = { code: "source_not_switched", params: { to: "pi" } }
    switches.mockRejectedValue(error)
    let how: unknown
    await act(async () => {
      how = await result.current.pick({ agent: "pi" })
    })
    expect(how).toEqual({ type: "failed", error })
    expect(result.current).toMatchObject({
      composerAgent: "codex",
      pending: null,
    })
  })

  it("counts another source of the same agent as no other agent", async () => {
    reads.mockResolvedValue(on("codex", { next: { instance: "codex@work" } }))
    const { result } = await surface()
    expect(result.current).toMatchObject({
      composerAgent: "codex",
      pending: null,
    })
  })

  it("says that a message's fate isn't known, until the user has settled it", async () => {
    reads.mockResolvedValue(on("codex", { unsettled: "pi" }))
    const { result } = await surface()
    expect(result.current.unsettled).toBe("pi")
    const message = { id: "op-1", text: "fix it" }
    vi.mocked(settleAgentSwitch).mockResolvedValue({
      source: on("codex"),
      message,
    })
    const back = await act(() => result.current.settle(false))
    expect(settleAgentSwitch).toHaveBeenCalledWith(5, false)
    expect(back).toEqual(message)
    expect(result.current.unsettled).toBeNull()
  })
})
