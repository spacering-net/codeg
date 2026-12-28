import { act, renderHook } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import type { AgentInstallEvent } from "@/lib/types"

import { useInstallLogs } from "./use-install-logs"

const events = vi.hoisted(() => ({
  send: (() => {}) as (event: unknown) => void,
}))
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn(async (_event: string, handler: () => void) => {
    events.send = handler
    return () => {}
  }),
}))

const say = (task_id: string, kind: AgentInstallEvent["kind"], payload = "") =>
  act(() => events.send({ task_id, kind, payload }))

beforeEach(() => vi.clearAllMocks())

describe("useInstallLogs", () => {
  it("has what the backend does by itself, of each agent", () => {
    const { result } = renderHook(() => useInstallLogs())
    const gemini = "readiness-install/gemini/7e1d"
    const goose = "readiness-install/custom:goose/90ab"
    say(gemini, "started")
    say(gemini, "log", "$ npm install")
    say(goose, "started")
    say(goose, "failed", "no space left")
    say(gemini, "completed", "installed")
    expect(result.current.logs).toEqual({
      gemini: ["$ npm install", "installed"],
      "custom:goose": ["ERROR: no space left"],
    })
  })

  it("has what this page does, and starts afresh with the next one", async () => {
    const { result } = renderHook(() => useInstallLogs())
    await act(() => result.current.follow("one", "gemini"))
    say("one", "started")
    say("one", "log", "first")
    say("someone-else", "log", "not ours")
    expect(result.current.logs).toEqual({ gemini: ["first"] })

    await act(() => result.current.follow("two", "gemini"))
    say("two", "started")
    expect(result.current.logs).toEqual({ gemini: [] })
  })
})
