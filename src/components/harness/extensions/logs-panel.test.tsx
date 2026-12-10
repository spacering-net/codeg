import { act, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
const toasts = vi.hoisted(() => ({
  success: vi.fn(),
  error: vi.fn(),
  info: vi.fn(),
  warning: vi.fn(),
}))
vi.mock("sonner", () => ({ toast: Object.assign(vi.fn(), toasts) }))

import { MAX_LOG_WAIT_MS } from "@/lib/extensions/api"
import { resetExtensionsEnabled } from "@/lib/extensions/experimental"
import { useExtensionsStore } from "@/stores/extensions-store"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type {
  ExtensionLogLine,
  LogLevel,
  LogsResponse,
} from "@/lib/extensions/types.gen"
import { ExtensionLogsPanel } from "./logs-panel"
import { fill, m, Providers } from "./test-fixtures"

let backend: MockTransport

function line(seq: number, level: LogLevel, message: string): ExtensionLogLine {
  return {
    seq,
    at: Date.UTC(2026, 11, 7, 6, 2, 11),
    level,
    source: "log",
    message,
  }
}

function answer(
  lines: ExtensionLogLine[],
  overrides: Partial<LogsResponse> = {}
): LogsResponse {
  return {
    lines,
    next: lines.length > 0 ? lines[lines.length - 1].seq + 1 : 0,
    gap: false,
    runtime: { kind: "running", pid: 48211 },
    ...overrides,
  }
}

beforeEach(() => {
  localStorage.clear()
  resetExtensionsEnabled()
  // The switch as the window's ExtensionsSync mirrors it.
  useExtensionsStore.setState({ enabled: true })
  for (const fn of Object.values(toasts)) fn.mockReset()
  backend = createMockTransport({ mode: "tauri" })
  backend.answer("get_experimental_settings", { extensions: true })
})

afterEach(() => {
  resetExtensionsEnabled()
  useExtensionsStore.setState(useExtensionsStore.getInitialState(), true)
})

function renderLogs() {
  return render(
    <Providers>
      <ExtensionLogsPanel instance="acme.guard" />
    </Providers>
  )
}

describe("harness logs panel", () => {
  it("shows the log lines and filters warnings and errors", async () => {
    backend.answerOnce(
      "extensions_logs",
      answer([
        line(1, "info", "activated"),
        line(2, "warn", "storage/set took 812 ms"),
        line(3, "error", "hook failed"),
      ])
    )
    // Following: the waiting read stays open for the rest of the test.
    backend.defer("extensions_logs")
    renderLogs()
    const user = userEvent.setup()

    expect(await screen.findByText(/activated/)).toBeInTheDocument()
    expect(screen.getByText(/storage\/set took 812 ms/)).toBeInTheDocument()
    expect(screen.getByText(/hook failed/)).toBeInTheDocument()
    // What the process is doing heads the panel.
    expect(
      screen.getByText(
        fill(m.logs.runtimeWithPid, {
          runtime: m.runtime.running,
          pid: "48211",
        })
      )
    ).toBeInTheDocument()

    await user.click(screen.getByRole("radio", { name: m.logs.warnings }))
    expect(screen.queryByText(/activated/)).toBeNull()
    expect(screen.getByText(/storage\/set took 812 ms/)).toBeInTheDocument()
    expect(screen.getByText(/hook failed/)).toBeInTheDocument()

    await user.click(screen.getByRole("radio", { name: m.logs.errors }))
    expect(screen.queryByText(/storage\/set/)).toBeNull()
    expect(screen.getByText(/hook failed/)).toBeInTheDocument()

    await user.click(screen.getByRole("radio", { name: m.logs.all }))
    expect(screen.getByText(/activated/)).toBeInTheDocument()
  })

  it("follows new lines with a waiting read and stops when the tab closes", async () => {
    backend.answerOnce("extensions_logs", answer([line(1, "info", "first")]))
    const second = backend.defer("extensions_logs")
    const third = backend.defer("extensions_logs")
    const { unmount } = renderLogs()

    expect(await screen.findByText(/first/)).toBeInTheDocument()
    const calls = () => backend.callsTo("extensions_logs")
    expect(calls()[0].args).toEqual({
      instance: "acme.guard",
      after: 0,
      waitMs: null,
    })
    await waitFor(() => expect(second.called).toBe(true))
    expect(second.call?.args).toEqual({
      instance: "acme.guard",
      after: 2,
      waitMs: MAX_LOG_WAIT_MS,
    })

    await act(async () => {
      second.resolve(answer([line(2, "info", "second")]))
    })
    expect(await screen.findByText(/second/)).toBeInTheDocument()
    await waitFor(() => expect(third.called).toBe(true))
    expect(third.call?.args).toMatchObject({
      after: 3,
      waitMs: MAX_LOG_WAIT_MS,
    })

    // Closed: the read in flight is dropped and nothing more is asked.
    unmount()
    await act(async () => {
      third.resolve(answer([line(3, "info", "third")]))
      await Promise.resolve()
    })
    expect(calls()).toHaveLength(3)
  })

  it("cancels the read in flight when the tab closes", async () => {
    backend.answerOnce("extensions_logs", answer([line(1, "info", "first")]))
    const waiting = backend.defer("extensions_logs")
    const { unmount } = renderLogs()

    await waitFor(() => expect(waiting.called).toBe(true))
    const signal = waiting.call?.options?.signal
    expect(signal?.aborted).toBe(false)
    // In a browser this aborts the request and frees its connection.
    unmount()
    expect(signal?.aborted).toBe(true)
  })

  it("keeps following after a failed read, trying again after a pause", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      backend.answerOnce("extensions_logs", answer([line(1, "info", "first")]))
      const failed = backend.defer("extensions_logs")
      const retried = backend.defer("extensions_logs")
      // The read after it stays open for the rest of the test.
      backend.defer("extensions_logs")
      const { unmount } = renderLogs()
      await waitFor(() => expect(failed.called).toBe(true))

      await act(async () => {
        failed.reject("backend restarting")
      })
      expect(await screen.findByText("backend restarting")).toBeInTheDocument()
      expect(retried.called).toBe(false)

      await act(async () => {
        await vi.advanceTimersByTimeAsync(3_000)
      })
      await waitFor(() => expect(retried.called).toBe(true))
      expect(retried.call?.args).toMatchObject({
        after: 2,
        waitMs: MAX_LOG_WAIT_MS,
      })
      await act(async () => {
        retried.resolve(answer([line(2, "info", "second")]))
      })
      expect(await screen.findByText(/second/)).toBeInTheDocument()
      // Answered again: the failure is no longer shown.
      expect(screen.queryByText("backend restarting")).toBeNull()
      unmount()
    } finally {
      vi.useRealTimers()
    }
  })

  it("says when lines were dropped", async () => {
    backend.answerOnce(
      "extensions_logs",
      answer([line(40, "info", "after the gap")], { gap: true })
    )
    backend.defer("extensions_logs")
    renderLogs()

    expect(await screen.findByText(/after the gap/)).toBeInTheDocument()
    expect(screen.getByText(m.logs.gap)).toBeInTheDocument()
  })

  it("copies the shown lines", async () => {
    backend.answerOnce(
      "extensions_logs",
      answer([line(1, "info", "activated"), line(2, "error", "hook failed")])
    )
    backend.defer("extensions_logs")
    const user = userEvent.setup()
    renderLogs()

    await screen.findByText(/activated/)
    await user.click(screen.getByRole("radio", { name: m.logs.errors }))
    await user.click(screen.getByRole("button", { name: m.logs.copy }))
    await waitFor(() =>
      expect(toasts.success).toHaveBeenCalledWith(m.logs.copied)
    )
    const copied = await navigator.clipboard.readText()
    // Only what is shown: the error, not the info line.
    expect(copied).toContain("error hook failed")
    expect(copied).not.toContain("activated")
  })
})
