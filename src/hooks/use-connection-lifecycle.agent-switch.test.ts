/**
 * A draft connects anew for the agent selected; a conversation with a row goes
 * to another agent with a message, and its connection goes along.
 *
 * While a draft switches agents, the connection under its key can still belong
 * to the agent the user just left — for a moment, or for good when the new pick
 * can't connect (its preflight refuses it before anything is torn down). The
 * surfaces then show what is known of the SELECTED agent. An edit to one of its
 * options must not reach the other agent's connection: it would hand that agent
 * a value from a list that isn't its own and file it under that agent's saved
 * preferences, which its next connect ships back.
 */

import { act, renderHook } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("next-intl", () => ({
  useTranslations: () => (key: string) => key,
}))

vi.mock("@/contexts/acp-connections-context", () => {
  const actions = {
    setActiveKey: vi.fn(),
    releaseActiveKey: vi.fn(),
    touchActivity: vi.fn(),
  }
  return { useAcpActions: () => actions }
})

vi.mock("@/contexts/task-context", () => {
  const context = { addTask: vi.fn(), updateTask: vi.fn(), removeTask: vi.fn() }
  return { useTaskContext: () => context }
})

const conn = vi.hoisted(() => ({
  agentType: null as string | null,
  connect: vi.fn(() => Promise.resolve()),
  sendPrompt: vi.fn(() => Promise.resolve(true)),
  setMode: vi.fn(() => Promise.resolve()),
  setConfigOption: vi.fn(() => Promise.resolve(true)),
}))

vi.mock("@/hooks/use-connection", () => {
  const noop = vi.fn().mockResolvedValue(undefined)
  return {
    useConnection: () => ({
      status: "connected",
      agentType: conn.agentType,
      connectError: null,
      selectorsReady: true,
      connect: conn.connect,
      disconnect: noop,
      sendPrompt: conn.sendPrompt,
      setMode: conn.setMode,
      setConfigOption: conn.setConfigOption,
      cancel: noop,
      modes: null,
      configOptions: null,
      isViewer: false,
      backgroundOutstanding: 0,
      asyncTasks: [],
      remoteControl: null,
      agentsAtWork: [],
      agentsMail: false,
    }),
  }
})

const agentOfNextMessage = vi.hoisted(() => vi.fn())
const refreshSources = vi.hoisted(() => vi.fn())
vi.mock("@/stores/conversation-source-store", async (orig) => ({
  ...(await orig<typeof import("@/stores/conversation-source-store")>()),
  agentOfNextMessage,
  refreshConversationSource: vi.fn(),
}))
vi.mock("@/stores/sources-store", async (orig) => ({
  ...(await orig<typeof import("@/stores/sources-store")>()),
  refreshSources,
}))

import {
  useConnectionLifecycle,
  type UseConnectionLifecycleReturn,
} from "@/hooks/use-connection-lifecycle"
import { ConnectionReplacedError } from "@/lib/connection-replaced"
import type { AgentType } from "@/lib/types"

beforeEach(() => {
  vi.clearAllMocks()
  agentOfNextMessage.mockReturnValue(null)
})

function renderDraft() {
  return renderHook(() =>
    useConnectionLifecycle({
      contextKey: "draft-tab",
      agentType: "codex",
      isActive: false,
    })
  )
}

describe("useConnectionLifecycle config edits across an agent switch", () => {
  beforeEach(() => {
    conn.agentType = null
    conn.setConfigOption.mockClear()
  })

  it("keeps an edit off a connection that belongs to the previous agent", async () => {
    conn.agentType = "claude_code"
    const { result } = renderDraft()

    const taken = result.current.handleSetConfigOption("model", "gpt-5.4")

    // Said to the caller, which keeps it for the connection to come.
    await expect(taken).resolves.toBe(false)
    expect(conn.setConfigOption).not.toHaveBeenCalled()
  })

  it("applies the edit once the connection is the selected agent's", async () => {
    conn.agentType = "codex"
    const { result } = renderDraft()

    const taken = result.current.handleSetConfigOption("model", "gpt-5.4")

    await expect(taken).resolves.toBe(true)
    expect(conn.setConfigOption).toHaveBeenCalledWith(
      "model",
      "gpt-5.4",
      undefined
    )
  })
})

describe("useConnectionLifecycle across an agent switch", () => {
  const render = (conversationId?: number) =>
    renderHook(
      ({ agentType }: { agentType: AgentType }) =>
        useConnectionLifecycle({
          contextKey: "tab-1",
          agentType,
          isActive: true,
          workingDir: "/repo",
          sessionId: "s-1",
          conversationId,
        }),
      { initialProps: { agentType: "claude_code" as AgentType } }
    )

  it("connects a draft anew for the agent selected", async () => {
    const { rerender } = render()
    await act(async () => rerender({ agentType: "codex" }))

    expect(conn.connect).toHaveBeenCalledTimes(2)
    expect(conn.connect).toHaveBeenLastCalledWith(
      "codex",
      "/repo",
      "s-1",
      undefined
    )
  })

  it("leaves the connection of a conversation that goes to another agent", async () => {
    const { rerender } = render(5)
    await act(async () => rerender({ agentType: "codex" }))

    expect(conn.connect).toHaveBeenCalledTimes(1)
  })
})

describe("a message that takes its conversation to another agent", () => {
  const draft = {
    blocks: [{ type: "text" as const, text: "hello" }],
    displayText: "hello",
  }
  type SendOptions = Parameters<UseConnectionLifecycleReturn["handleSend"]>[2]
  const send = async (opts?: SendOptions) => {
    const { result } = renderHook(() =>
      useConnectionLifecycle({
        contextKey: "tab-1",
        agentType: "claude_code",
        isActive: false,
        workingDir: "/repo",
        conversationId: 5,
      })
    )
    await act(() => result.current.handleSend(draft, "plan", opts))
  }

  it("says so, and leaves the mode of the agent it leaves alone", async () => {
    agentOfNextMessage.mockReturnValue("codex")
    await send()

    expect(agentOfNextMessage).toHaveBeenCalledWith(5)
    expect(conn.setMode).not.toHaveBeenCalled()
    expect(conn.sendPrompt).toHaveBeenCalledExactlyOnceWith(
      draft.blocks,
      expect.objectContaining({ goesTo: "codex", workingDir: "/repo" })
    )
  })

  it("sets the mode of the agent it stays with", async () => {
    await send()

    expect(conn.setMode).toHaveBeenCalledExactlyOnceWith("plan")
    expect(conn.sendPrompt).toHaveBeenCalledExactlyOnceWith(
      draft.blocks,
      expect.not.objectContaining({ goesTo: expect.anything() })
    )
  })

  it.each([
    ["an edited one", { rewind: { itemId: "m-1", text: "before" } }],
    ["one that goes on with a turn", { continuesCutOff: true }],
  ])("keeps %s where it is", async (_, opts) => {
    agentOfNextMessage.mockReturnValue("codex")
    await send(opts)

    expect(conn.setMode).toHaveBeenCalledOnce()
    expect(conn.sendPrompt).toHaveBeenCalledExactlyOnceWith(
      draft.blocks,
      expect.not.objectContaining({ goesTo: expect.anything() })
    )
  })

  it("doesn't go to the agent before when the pick didn't take", async () => {
    const refused = {
      code: "source_not_switched",
      message: "",
      params: { to: "codex" },
    }
    agentOfNextMessage.mockReturnValue(Promise.reject(refused))
    const onSendFailed = vi.fn()
    await send({ onSendFailed })

    expect(conn.sendPrompt).not.toHaveBeenCalled()
    expect(onSendFailed).toHaveBeenCalledExactlyOnceWith(refused)
    // What that agent can run on is read again, not the one before.
    expect(refreshSources).toHaveBeenCalledExactlyOnceWith("codex")
  })

  it("comes back in the user's words where nothing is connected any more", async () => {
    const logged = vi.spyOn(console, "error").mockImplementation(() => {})
    conn.sendPrompt.mockRejectedValueOnce(new ConnectionReplacedError(5))
    const onSendFailed = vi.fn()
    await send({ onSendFailed, showsSendFailure: true })

    expect(onSendFailed).toHaveBeenCalledExactlyOnceWith(
      new Error("errors.connectionFailed")
    )
    logged.mockRestore()
  })
})
