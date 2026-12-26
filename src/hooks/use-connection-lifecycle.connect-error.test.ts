/**
 * The composer's inline banner reads `autoConnectError`, which the hook used to
 * learn only from the promise its own auto-connect got back. A connect request
 * that lands while another is still in flight for the same key is PARKED: its
 * promise resolves at once, and the provider runs it later from the in-flight
 * call's cleanup, swallowing the rejection there. So when a draft switches
 * agents mid-connect and the agent picked last fails, the hook saw a success.
 * The provider still publishes that failure for the key (it is what the toast
 * and the status chip show); the banner has to read it too.
 */

import { renderHook } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"
import type { ConnectErrorInfo } from "@/contexts/acp-connections-context"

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
  status: null as string | null,
  connectError: null as ConnectErrorInfo | null,
  agentType: null as string | null,
  error: null as string | null,
  selectorsReady: false,
  // What the next connects reject with, or null: they resolve.
  rejection: null as unknown,
}))

vi.mock("@/hooks/use-connection", () => {
  // A parked request: the call resolves without saying how the request did.
  const connect = vi.fn(async () => {
    if (conn.rejection !== null) throw conn.rejection
  })
  const noop = vi.fn().mockResolvedValue(undefined)
  return {
    useConnection: () => ({
      status: conn.status,
      agentType: conn.agentType,
      connectError: conn.connectError,
      error: conn.error,
      selectorsReady: conn.selectorsReady,
      hasCachedSelectors: false,
      connect,
      disconnect: noop,
      sendPrompt: noop,
      setMode: noop,
      setConfigOption: noop,
      cancel: noop,
      modes: null,
      configOptions: null,
      isViewer: false,
      backgroundOutstanding: 0,
      asyncTasks: [],
      remoteControl: null,
      delegatedChildren: [],
    }),
  }
})

const refreshed = vi.hoisted(() => ({
  sources: vi.fn(),
  conversation: vi.fn(),
}))
vi.mock("@/stores/sources-store", async (orig) => ({
  ...(await orig<typeof import("@/stores/sources-store")>()),
  refreshSources: refreshed.sources,
}))
vi.mock("@/stores/conversation-source-store", async (orig) => ({
  ...(await orig<typeof import("@/stores/conversation-source-store")>()),
  refreshConversationSource: refreshed.conversation,
}))

import { useConnectionLifecycle } from "@/hooks/use-connection-lifecycle"

function renderDraft() {
  return renderHook(() =>
    useConnectionLifecycle({
      contextKey: "draft-tab",
      agentType: "codex",
      isActive: true,
      workingDir: "/tmp/proj",
    })
  )
}

describe("useConnectionLifecycle autoConnectError", () => {
  beforeEach(() => {
    conn.status = null
    conn.connectError = null
    conn.agentType = null
    conn.error = null
    conn.selectorsReady = false
    conn.rejection = null
  })

  it("reads the reason out of the error the web client gets", async () => {
    const logged = vi.spyOn(console, "error").mockImplementation(() => {})
    conn.rejection = {
      code: "task_execution_failed",
      message: "the rollout file is unreadable",
    }
    const { result } = renderDraft()
    await vi.waitFor(() => {
      expect(result.current.autoConnectError).toBe(
        "the rollout file is unreadable"
      )
    })
    logged.mockRestore()
  })

  it("leaves a refusal for what it runs on to the composer, read again", async () => {
    conn.rejection = {
      code: "source_gone",
      message: "gone",
      params: { instance: "codex@work", because: "turned_off" },
    }
    const { result } = renderDraft()
    await vi.waitFor(() =>
      expect(refreshed.sources).toHaveBeenCalledWith("codex")
    )
    expect(result.current.autoConnectError).toBeNull()
    // A draft has no source of its own to read.
    expect(refreshed.conversation).not.toHaveBeenCalled()
  })

  it("reports why an agent quit before its session came up", () => {
    conn.status = "disconnected"
    conn.agentType = "codex"
    conn.error = "agent exited: code 1"
    expect(renderDraft().result.current.autoConnectError).toBe(
      "agent exited: code 1"
    )

    // Trying again: nothing has failed yet.
    conn.status = "connecting"
    expect(renderDraft().result.current.autoConnectError).toBeNull()
  })

  it("does not blame the connection for an error of a session that was up", () => {
    conn.status = "disconnected"
    conn.agentType = "codex"
    conn.error = "last turn failed"
    conn.selectorsReady = true
    expect(renderDraft().result.current.autoConnectError).toBeNull()
  })

  it("reports the published failure of a request that was parked", async () => {
    conn.connectError = {
      agentType: "codex",
      title: "connectFailedTitle",
      detail: "spawn failed: exit code 1",
      opensAgentSettings: false,
    }
    const { result } = renderDraft()
    // Let the auto-connect promise resolve, as a parked request's does.
    await vi.waitFor(() => {
      expect(result.current.autoConnectError).toBe("spawn failed: exit code 1")
    })
  })

  it("falls back to the title when the failure has nothing more to say", () => {
    conn.connectError = {
      agentType: "codex",
      title: "Codex's ACP adapter is not installed",
      detail: null,
      opensAgentSettings: true,
    }
    const { result } = renderDraft()
    expect(result.current.autoConnectError).toBe(
      "Codex's ACP adapter is not installed"
    )
  })

  it("ignores a failure published for another agent", () => {
    conn.connectError = {
      agentType: "claude_code",
      title: "connectFailedTitle",
      detail: "old agent failed",
      opensAgentSettings: false,
    }
    const { result } = renderDraft()
    expect(result.current.autoConnectError).toBeNull()
  })

  it("stays quiet once the session is up", () => {
    conn.status = "connected"
    conn.connectError = {
      agentType: "codex",
      title: "connectFailedTitle",
      detail: "stale",
      opensAgentSettings: false,
    }
    const { result } = renderDraft()
    expect(result.current.autoConnectError).toBeNull()
  })
})
