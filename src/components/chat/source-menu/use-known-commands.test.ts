import { act, renderHook } from "@testing-library/react"
import { beforeEach, expect, it } from "vitest"

import { rememberAdvertisedCommands } from "@/lib/advertised-commands-store"
import type { AgentType } from "@/lib/types"

import { useKnownCommands } from "./use-known-commands"

beforeEach(() => localStorage.clear())

it("offers what the agent last had in the folder, by name", () => {
  const { result, rerender } = renderHook(
    ({ agent }: { agent: AgentType | null }) =>
      useKnownCommands(agent, "/known"),
    { initialProps: { agent: "pi" as AgentType | null } }
  )
  expect(result.current).toBeNull()

  act(() => rememberAdvertisedCommands("pi", "/known", [{ name: "review" }]))
  expect(result.current).toEqual([{ name: "review", description: "" }])
  // The same list for the same commands: the composer reads it as one.
  const list = result.current
  rerender({ agent: "pi" })
  expect(result.current).toBe(list)

  rerender({ agent: "codex" })
  expect(result.current).toBeNull()
  rerender({ agent: null })
  expect(result.current).toBeNull()
})
