import { beforeEach, describe, expect, it } from "vitest"

import {
  defaultsForPick,
  expectedAtPick,
  type AgentPick,
} from "@/lib/agent-pick-settings"
import type { KnownAgentOptions } from "@/lib/known-agent-options"
import { saveConfigPreference } from "@/lib/selector-prefs-storage"
import type { SessionConfigOptionInfo } from "@/lib/types"

const select = (
  id: string,
  category: string,
  values: string[]
): SessionConfigOptionInfo => ({
  id,
  name: id,
  category,
  kind: {
    type: "select",
    current_value: "",
    options: values.map((value) => ({ value, name: value })),
    groups: [],
  },
})

/** An agent whose mode is an option of two, new conversations of which begin
 *  with the last word on everything. */
const known: KnownAgentOptions = {
  modes: [
    { id: "ask", name: "Ask" },
    { id: "full", name: "Full" },
  ],
  options: [
    select("mode", "mode", ["ask", "full"]),
    select("model", "model", ["opus", "mini"]),
    select("effort", "thought_level", ["minimal", "low", "high"]),
    select("speed", "speed", ["off", "fast", "faster"]),
  ],
  others: [],
  starts: [
    {
      folder: "/repo",
      values: {
        mode: "full",
        options: { mode: "full", model: "mini", effort: "high", speed: "fast" },
      },
    },
  ],
  prompt: null,
}
const PICK: AgentPick = {
  agent: "pi",
  model: null,
  start: null,
  option: { agent: "pi", instance: "pi", start: { mode: "ask" } },
  saving: false,
}

function shown(pick: Partial<AgentPick>, before?: Record<string, string>) {
  const { modes, options } = expectedAtPick(
    known,
    { ...PICK, ...pick },
    "/repo",
    before && { options: before }
  )
  return {
    in: modes?.current_mode_id,
    ...Object.fromEntries(
      options.map((option) => [option.id, option.kind.current_value])
    ),
  }
}

beforeEach(() => localStorage.clear())

describe("what a picked agent begins with", () => {
  it("is what a new conversation does, but for the mode", () => {
    expect(shown({})).toEqual({
      in: "ask",
      mode: "ask",
      model: "mini",
      effort: "high",
      speed: "fast",
    })
  })

  it("is what the conversation had there, and none of what it hadn't", () => {
    const start = { mode: "ask", options: { effort: "low" } }
    const option = { agent: "pi", instance: "pi", model: "opus", start }
    expect(shown({ option })).toEqual({
      in: "ask",
      mode: "ask",
      model: "opus",
      effort: "low",
    })
  })

  it("is what was set for it, over either", () => {
    const start = { mode: "full", options: { effort: "low" } }
    expect(shown({ model: "opus", start })).toEqual({
      in: "full",
      mode: "full",
      model: "opus",
      effort: "low",
      speed: "fast",
    })
  })

  it("names no mode where nobody does, and lists them all the same", () => {
    expect(shown({ option: { agent: "pi", instance: "pi" } })).toMatchObject({
      in: "",
      mode: "",
    })
    // Nor before the backend has said, where one it had is no word on now.
    const before = { mode: "full", model: "opus" }
    expect(shown({ option: null }, before)).toEqual({
      in: "",
      mode: "",
      model: "opus",
    })
    expect(shown({ option: null })).toEqual({
      in: "",
      mode: "",
      model: "",
      effort: "",
      speed: "",
    })
  })

  it("claims none of the user's defaults that didn't go along", () => {
    saveConfigPreference("pi", "effort", "low")
    saveConfigPreference("pi", "speed", "fast")
    // On their way with the pick.
    expect(shown({ saving: true })).toMatchObject({ effort: "low" })
    expect(shown({})).toEqual({ in: "ask", mode: "ask", model: "mini" })
  })
})

describe("the user's defaults that go along", () => {
  beforeEach(() => {
    saveConfigPreference("pi", "mode", "full")
    saveConfigPreference("pi", "model", "opus")
    saveConfigPreference("pi", "effort", "max")
    saveConfigPreference("pi", "speed", "fast")
  })

  it("are the model and the effort, where the agent offers them", () => {
    const option = { agent: "pi", start: { mode: "ask" } }
    expect(defaultsForPick(option, known)).toEqual({ model: "opus" })
    saveConfigPreference("pi", "effort", "low")
    expect(defaultsForPick(option, known)).toEqual({
      model: "opus",
      effort: "low",
    })
    expect(defaultsForPick({ ...option, model: "mini" }, known)).toEqual({
      effort: "low",
    })
  })

  it("are none where the conversation has its own, or what there is isn't known", () => {
    const start = { options: { effort: "high" } }
    expect(defaultsForPick({ agent: "pi", start }, known)).toEqual({})
    expect(defaultsForPick({ agent: "pi" }, null)).toEqual({})
  })
})
