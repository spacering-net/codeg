/**
 * A failed `sendPrompt` must be user-visible.
 *
 * The composer clears itself synchronously on send (fire-and-forget), so a
 * rejection with no toast — e.g. the plain-text 413 axum's `DefaultBodyLimit`
 * returns for an oversized `/acp_prompt` body, or a `prompt_hydration`
 * failure for a deleted upload — used to look like the message simply
 * vanished. These tests pin the two contractual behaviors of the catch
 * branch in `useConnectionLifecycle.handleSend`:
 *
 * 1. `TurnBusyError` is NOT an error: it routes to `onTurnInProgress` (the
 *    caller re-queues the draft) with no toast.
 * 2. Everything else surfaces as a `sendPromptFailed` error toast, preferring
 *    the structured backend message when one is present.
 */

import { act, renderHook } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { trackPromptSend } from "@/components/chat/composer/unsent-prompts"
import { acpPromptsSent, type PromptSendWatch } from "@/lib/api"
import { ConnectionReplacedError } from "@/lib/connection-replaced"
import { AlreadyContinuedError } from "@/lib/extensions/acp-compat"
import { DeliveryUnknownError } from "@/lib/prompt-delivery"
import { TurnBusyError } from "@/lib/turn-busy"
import type { PromptDelivery } from "@/lib/types"
import {
  forgetPrompts,
  resetUnsentPrompts,
  setQueueAside,
} from "@/stores/unsent-prompts-store"

const toastError = vi.fn()

vi.mock("sonner", () => ({
  toast: {
    error: (...args: unknown[]) => toastError(...args),
    success: vi.fn(),
    warning: vi.fn(),
    message: vi.fn(),
  },
}))

vi.mock("next-intl", () => ({
  useTranslations: () => (key: string, params?: Record<string, unknown>) =>
    params ? `${key}:${JSON.stringify(params)}` : key,
}))

const sendPrompt = vi.fn()

vi.mock("@/contexts/acp-connections-context", () => ({
  useAcpActions: () => ({
    setActiveKey: vi.fn(),
    releaseActiveKey: vi.fn(),
    touchActivity: vi.fn(),
  }),
}))

vi.mock("@/contexts/task-context", () => ({
  useTaskContext: () => ({
    addTask: vi.fn(),
    updateTask: vi.fn(),
    removeTask: vi.fn(),
  }),
}))

vi.mock("@/hooks/use-connection", () => ({
  useConnection: () => ({
    status: "connected",
    selectorsReady: true,
    connect: vi.fn().mockResolvedValue(undefined),
    disconnect: vi.fn().mockResolvedValue(undefined),
    sendPrompt,
    setMode: vi.fn().mockResolvedValue(undefined),
    setConfigOption: vi.fn().mockResolvedValue(undefined),
    cancel: vi.fn().mockResolvedValue(undefined),
    modes: null,
    configOptions: null,
    isViewer: false,
    backgroundOutstanding: 0,
    asyncTasks: [],
    remoteControl: null,
    agentsAtWork: [],
    agentsMail: false,
  }),
}))

vi.mock("@/lib/api", async (orig) => ({
  ...(await orig<typeof import("@/lib/api")>()),
  acpPromptsSent: vi.fn(),
}))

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

function draft() {
  return {
    blocks: [{ type: "text" as const, text: "hello" }],
    displayText: "hello",
  }
}

function renderLifecycle(conversationId?: number) {
  return renderHook(() =>
    useConnectionLifecycle({
      contextKey: "ctx-1",
      agentType: "claude_code",
      isActive: true,
      conversationId,
    })
  )
}

async function flush() {
  await Promise.resolve()
  await Promise.resolve()
}

describe("useConnectionLifecycle send-failure surfacing", () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  it("toasts a structured backend error with its message", async () => {
    // Shape produced by the web transport for a JSON `AppCommandError`
    // response — e.g. a prompt_hydration failure for a deleted upload.
    sendPrompt.mockRejectedValue({
      code: "task_execution_failed",
      message: "image attachment unavailable: /uploads/x.png",
    })
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => {})

    const { result } = renderLifecycle()
    await act(async () => {
      result.current.handleSend(draft())
      await flush()
    })

    expect(toastError).toHaveBeenCalledTimes(1)
    expect(String(toastError.mock.calls[0][0])).toContain(
      "image attachment unavailable: /uploads/x.png"
    )
    consoleError.mockRestore()
  })

  it("toasts the fallback shape the transport builds for a plain-text 413", async () => {
    // `web-transport` falls back to `{ message: "HTTP 413" }` when the
    // response body isn't JSON (axum's DefaultBodyLimit rejection).
    sendPrompt.mockRejectedValue({ code: "http_error", message: "HTTP 413" })
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => {})

    const { result } = renderLifecycle()
    await act(async () => {
      result.current.handleSend(draft())
      await flush()
    })

    expect(toastError).toHaveBeenCalledTimes(1)
    expect(String(toastError.mock.calls[0][0])).toContain("HTTP 413")
    consoleError.mockRestore()
  })

  it("invokes onSendFailed (after the toast) so the caller can settle optimistic state", async () => {
    const error = { code: "http_error", message: "HTTP 413" }
    sendPrompt.mockRejectedValue(error)
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => {})
    const calls: string[] = []
    toastError.mockImplementation(() => calls.push("toast"))
    const onSendFailed = vi.fn(() => calls.push("onSendFailed"))

    const { result } = renderLifecycle()
    await act(async () => {
      result.current.handleSend(draft(), null, { onSendFailed })
      await flush()
    })

    expect(onSendFailed).toHaveBeenCalledTimes(1)
    expect(onSendFailed).toHaveBeenCalledWith(error)
    // Toast first, then the state rollback — the rollback must not hide the
    // failure from the user.
    expect(calls).toEqual(["toast", "onSendFailed"])
    consoleError.mockRestore()
  })

  it("raises no toast for a caller that shows the failure itself", async () => {
    const error = { code: "http_error", message: "HTTP 413" }
    sendPrompt.mockRejectedValue(error)
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => {})
    const onSendFailed = vi.fn()

    const { result } = renderLifecycle()
    await act(async () => {
      result.current.handleSend(draft(), null, {
        onSendFailed,
        showsSendFailure: true,
      })
      await flush()
    })

    expect(toastError).not.toHaveBeenCalled()
    expect(onSendFailed).toHaveBeenCalledExactlyOnceWith(error)
    consoleError.mockRestore()
  })

  it("raises no toast when it is refused for what the conversation runs on", async () => {
    const error = {
      code: "source_gone",
      message: "gone",
      params: { instance: "claude_code@work", because: "removed" },
    }
    sendPrompt.mockRejectedValue(error)
    const onSendFailed = vi.fn()

    const { result } = renderLifecycle(5)
    await act(async () => {
      result.current.handleSend(draft(), null, { onSendFailed })
      await flush()
    })

    expect(toastError).not.toHaveBeenCalled()
    expect(onSendFailed).toHaveBeenCalledExactlyOnceWith(error)
    // What the composer says of it is read again.
    expect(refreshed.sources).toHaveBeenCalledWith("claude_code")
    expect(refreshed.conversation).toHaveBeenCalledWith(5)
  })

  it("routes TurnBusyError to onTurnInProgress with no toast and no onSendFailed", async () => {
    sendPrompt.mockRejectedValue(new TurnBusyError())
    const onTurnInProgress = vi.fn()
    const onSendFailed = vi.fn()

    const { result } = renderLifecycle()
    await act(async () => {
      result.current.handleSend(draft(), null, {
        onTurnInProgress,
        onSendFailed,
      })
      await flush()
    })

    expect(onTurnInProgress).toHaveBeenCalledTimes(1)
    expect(onSendFailed).not.toHaveBeenCalled()
    expect(toastError).not.toHaveBeenCalled()
  })

  it("is no failure when somebody else continued the cut-off turn first", async () => {
    sendPrompt.mockRejectedValue(new AlreadyContinuedError())
    const onAlreadyContinued = vi.fn()
    const onSendFailed = vi.fn()

    const { result } = renderLifecycle()
    await act(async () => {
      result.current.handleSend(draft(), null, {
        continuesCutOff: true,
        onAlreadyContinued,
        onSendFailed,
      })
      await flush()
    })

    expect(sendPrompt).toHaveBeenCalledWith(
      draft().blocks,
      expect.objectContaining({ continuesCutOff: true })
    )
    expect(onAlreadyContinued).toHaveBeenCalledTimes(1)
    expect(onSendFailed).not.toHaveBeenCalled()
    expect(toastError).not.toHaveBeenCalled()
  })

  // Sent again under its id once the conversation is open again: no failure.
  const GONE = {
    code: "task_execution_failed",
    message: "connection not found: c-1",
  }
  it.each([
    ["ended", GONE],
    [
      "lost its agent",
      { ...GONE, message: "agent process exited unexpectedly" },
    ],
    ["was left by its conversation", new ConnectionReplacedError(5)],
  ])("says that nothing was sent when the connection %s", async (_, error) => {
    sendPrompt.mockRejectedValue(error)
    const onNotSent = vi.fn()
    const onSendFailed = vi.fn()

    const { result } = renderLifecycle()
    await act(async () => {
      await result.current.handleSend(draft(), null, {
        onNotSent,
        onSendFailed,
      })
    })

    expect(onNotSent).toHaveBeenCalledTimes(1)
    expect(onSendFailed).not.toHaveBeenCalled()
    expect(toastError).not.toHaveBeenCalled()
  })

  it.each([
    ["an edited message", { rewind: { itemId: "m-1", text: "before" } }, false],
    ["one an older server took", {}, true],
  ])("fails %s then, as ever", async (_, opts, olderServer) => {
    sendPrompt.mockImplementation(
      async (_blocks: unknown, sent: { watch?: PromptSendWatch }) => {
        if (olderServer) sent.watch?.onNoRecord?.()
        throw GONE
      }
    )
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => {})
    const onNotSent = vi.fn()
    const onSendFailed = vi.fn()

    const { result } = renderLifecycle()
    await act(async () => {
      await result.current.handleSend(draft(), null, {
        ...opts,
        onNotSent,
        onSendFailed,
      })
    })

    expect(onNotSent).not.toHaveBeenCalled()
    expect(onSendFailed).toHaveBeenCalledExactlyOnceWith(GONE)
    consoleError.mockRestore()
  })

  it("tells an admitted message from one that found no connection", async () => {
    const onAdmitted = vi.fn()
    const onNotSent = vi.fn()
    const { result } = renderLifecycle()
    const send = () =>
      act(async () => {
        await result.current.handleSend(draft(), null, {
          onAdmitted,
          onNotSent,
        })
      })
    sendPrompt.mockResolvedValue(true)
    await send()
    expect(onAdmitted).toHaveBeenCalledTimes(1)
    expect(onNotSent).not.toHaveBeenCalled()
    sendPrompt.mockResolvedValue(false)
    await send()
    expect(onAdmitted).toHaveBeenCalledTimes(1)
    expect(onNotSent).toHaveBeenCalledTimes(1)
    expect(toastError).not.toHaveBeenCalled()
  })

  it("does not toast on a successful send", async () => {
    sendPrompt.mockResolvedValue(undefined)

    const { result } = renderLifecycle()
    await act(async () => {
      result.current.handleSend(draft())
      await flush()
    })

    expect(sendPrompt).toHaveBeenCalledTimes(1)
    expect(toastError).not.toHaveBeenCalled()
  })
  // E2Efix7 (E2E-R-mac O5): once a send went to the backend and until it
  // answers (the extensions are still admitting it), the composer offers its
  // stop. Not while the send still waits for a selector change: a stop then
  // would not reach it.
  it("reports a sent prompt as admitting until the backend answers", async () => {
    let releaseSetter: () => void = () => {}
    const setter = new Promise<void>((resolve) => {
      releaseSetter = resolve
    })
    let answer: (sent: boolean) => void = () => {}
    sendPrompt.mockImplementation(
      async (_blocks: unknown, opts?: { onDispatch?: () => void }) => {
        await setter
        opts?.onDispatch?.()
        return new Promise<boolean>((resolve) => {
          answer = resolve
        })
      }
    )

    const { result } = renderLifecycle()
    expect(result.current.admitting).toBe(false)
    let sent: Promise<void> = Promise.resolve()
    await act(async () => {
      sent = result.current.handleSend(draft())
      await flush()
    })
    // Still waiting for the selector change: nothing went out yet.
    expect(result.current.admitting).toBe(false)

    await act(async () => {
      releaseSetter()
      await setter
      await flush()
    })
    expect(result.current.admitting).toBe(true)

    await act(async () => {
      answer(true)
      await sent
    })
    expect(result.current.admitting).toBe(false)
  })
})

describe("useConnectionLifecycle on a send nobody waits for any more", () => {
  const OP = "op-1"
  const LOST = new DOMException("Aborted", "AbortError")
  const recorded = vi.mocked(acpPromptsSent)
  const told = {
    onAdmitted: vi.fn(),
    onNotSent: vi.fn(),
    onPromptDenied: vi.fn(),
    onSendFailed: vi.fn(),
  }
  const heard = () =>
    Object.entries(told).flatMap(([name, { mock }]) =>
      mock.calls.map((args) => [name, ...args])
    )

  /** A message of conversation 5 is out, and its answer doesn't come. */
  async function send(reachedBackend = Promise.resolve()) {
    const wentOut = vi.fn()
    sendPrompt.mockImplementation(
      async (
        _blocks: unknown,
        opts: { onDispatch: () => void; watch: PromptSendWatch }
      ) => {
        await reachedBackend
        opts.onDispatch()
        wentOut()
        return new Promise((_, reject) => {
          opts.watch.signal?.addEventListener("abort", () => reject(LOST))
        })
      }
    )
    const { onDispatch, watch } = trackPromptSend(
      { owner: 5, runtimeConversationId: 5 },
      { opId: OP, draft: draft(), modeId: null }
    )
    const { result } = renderLifecycle(5)
    let answered: Promise<void> = Promise.resolve()
    await act(async () => {
      answered = result.current.handleSend(draft(), null, {
        clientMessageId: OP,
        showsSendFailure: true,
        onDispatch,
        watch,
        ...told,
      })
      await flush()
    })
    return { result, wentOut, answered: () => answered }
  }

  beforeEach(() => {
    vi.clearAllMocks()
    resetUnsentPrompts()
    localStorage.clear()
  })

  // A message that didn't arrive goes back to where it was typed, as one that
  // is stopped while the backend admits it.
  it.each<[string, PromptDelivery | null, unknown[]]>([
    ["arrived", "sent", ["onAdmitted"]],
    [
      "didn't",
      "notSent",
      ["onPromptDenied", expect.objectContaining({ cancelled: true })],
    ],
    [
      "is unknown to have",
      "unknown",
      ["onSendFailed", expect.any(DeliveryUnknownError)],
    ],
    ["can't be asked about", null, ["onSendFailed", LOST]],
  ])(
    "asks once after Stop, and says so when the message %s",
    async (_what, known, outcome) => {
      const consoleError = vi
        .spyOn(console, "error")
        .mockImplementation(() => {})
      if (known) recorded.mockResolvedValue({ [OP]: known })
      else recorded.mockRejectedValue(new TypeError("Failed to fetch"))
      const { result, answered } = await send()
      expect(result.current.admitting).toBe(true)

      await act(async () => {
        result.current.handleCancel()
        await answered()
      })

      expect(recorded).toHaveBeenCalledTimes(1)
      expect(recorded.mock.calls[0][0]).toEqual([OP])
      expect(heard()).toEqual([outcome])
      expect(sendPrompt).toHaveBeenCalledTimes(1)
      expect(result.current.admitting).toBe(false)
      consoleError.mockRestore()
    }
  )

  it.each([
    ["closed", setQueueAside],
    ["deleted", forgetPrompts],
  ])("says nothing once its conversation is %s", async (_what, leave) => {
    const { answered } = await send()
    await act(async () => {
      leave(5)
      await answered()
    })
    expect(heard()).toEqual([])
    expect(recorded).not.toHaveBeenCalled()
    expect(toastError).not.toHaveBeenCalled()
  })

  it("doesn't let it go when that happened before it could", async () => {
    let ready: () => void = () => {}
    const { wentOut, answered } = await send(
      new Promise((resolve) => {
        ready = resolve
      })
    )
    await act(async () => {
      forgetPrompts(5)
      ready()
      await answered()
    })
    expect(wentOut).not.toHaveBeenCalled()
    expect(heard()).toEqual([])
  })
})
