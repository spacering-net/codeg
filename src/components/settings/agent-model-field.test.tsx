import { act, renderHook } from "@testing-library/react"
import { describe, expect, it, vi } from "vitest"

import type { ProviderModelsState } from "@/hooks/use-provider-models"
import type { AgentType } from "@/lib/types"

import { useAgentModel } from "./agent-model-field"

/** A service that answers with `ids`; `null`: it doesn't say. */
function service(ids: string[] | null): ProviderModelsState {
  const models = (ids ?? []).map((id) => ({ id }))
  return {
    request: null,
    missing: null,
    list: null,
    models: [],
    fetching: false,
    error: null,
    fetchNow: vi.fn(async () => (ids ? { url: "", models } : null)),
  }
}

/** The same once it has answered. */
function answered(ids: string[] | null): ProviderModelsState {
  const state = service(ids)
  const models = (ids ?? []).map((id) => ({ id }))
  return ids
    ? { ...state, list: { url: "", models }, models }
    : { ...state, error: { code: "unknown", message: "no", params: {} } }
}

function field(kind: AgentType, models: ProviderModelsState) {
  return renderHook(
    (props: { models: ProviderModelsState }) =>
      useAgentModel({ kind, models: props.models, listed: [], asks: false }),
    { initialProps: { models } }
  )
}

describe("the model of an agent that always has to be told", () => {
  it("is the first the service has", () => {
    const { result } = field("kimi_code", answered(["kimi-k3", "kimi-k2"]))
    expect(result.current).toMatchObject({
      value: "kimi-k3",
      isNeeded: true,
      isMissing: false,
    })
  })

  it("is waited for, and then the user's to name", async () => {
    for (const ids of [[], null]) {
      const { result, rerender } = field("cline", service(ids))
      // Adding asks the service, and doesn't go on without one.
      expect(result.current.isMissing).toBe(false)
      expect(await result.current.settle()).toBeNull()
      rerender({ models: answered(ids) })
      expect(result.current).toMatchObject({ isNeeded: true, isMissing: true })
      act(() => result.current.setValue("glm-5"))
      expect(result.current.isMissing).toBe(false)
      expect(await result.current.settle()).toMatchObject({ model: "glm-5" })
    }
  })

  it("isn't asked for where the agent has its own", async () => {
    const { result, rerender } = field("claude_code", service([]))
    expect(await result.current.settle()).toEqual({ model: "", ids: [] })
    rerender({ models: answered(null) })
    expect(result.current).toMatchObject({ isNeeded: false, isMissing: false })
  })
})
