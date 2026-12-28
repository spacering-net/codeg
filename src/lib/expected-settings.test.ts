import { describe, expect, it } from "vitest"

import {
  expectedModes,
  expectedOptions,
  optionsWithPicks,
  settingValuesOf,
} from "@/lib/expected-settings"
import type { KnownAgentOptions } from "@/lib/known-agent-options"
import type { SessionConfigOptionInfo } from "@/lib/types"

function select(
  id: string,
  current: string,
  values: string[],
  category: string | null = null
): SessionConfigOptionInfo {
  return {
    id,
    name: id,
    category,
    kind: {
      type: "select",
      current_value: current,
      options: values.map((value) => ({ value, name: value })),
      groups: [],
    },
  }
}

function toggle(id: string, on: boolean): SessionConfigOptionInfo {
  return { id, name: id, kind: { type: "boolean", current_value: on } }
}

const EFFORTS = ["low", "high", "max"]
const known: KnownAgentOptions = {
  modes: [
    { id: "auto", name: "Auto" },
    { id: "plan", name: "Plan" },
  ],
  options: [
    select("model", "", ["opus", "haiku"], "model"),
    toggle("web", false),
  ],
  others: [select("effort", "", EFFORTS)],
  starts: [],
  prompt: null,
}

const valuesOf = (options: SessionConfigOptionInfo[]) =>
  Object.fromEntries(
    options.map((option) => [option.id, option.kind.current_value])
  )

describe("expectedOptions", () => {
  it("puts them on what the session was set to, the ones it had only", () => {
    // The last session elsewhere had no effort levels; this one's model has.
    const opus = { model: "opus", effort: "high", web: "true" }
    expect(
      valuesOf(expectedOptions(known, { mode: null, options: opus }))
    ).toEqual({ model: "opus", web: true, effort: "high" })
    expect(
      valuesOf(
        expectedOptions(known, { mode: null, options: { model: "haiku" } })
      )
    ).toEqual({ model: "haiku" })
  })

  it("keeps a value the agent no longer lists, as the session would", () => {
    const values = { mode: null, options: { model: "opus-4" } }
    expect(valuesOf(expectedOptions(known, values))).toEqual({
      model: "opus-4",
    })
  })

  it("claims nothing when it isn't known what the session was set to", () => {
    // A switch can't be shown without claiming one of its two.
    expect(valuesOf(expectedOptions(known, null))).toEqual({ model: "" })
    // One of two modes isn't one.
    const mode = select("mode", "", ["build", "plan"])
    const twoModes = { ...known, options: [mode] }
    expect(valuesOf(expectedOptions(twoModes, null))).toEqual({ mode: "" })
  })

  it("lays the defaults for new conversations over what they begin with", () => {
    const start = { mode: null, options: { model: "opus", effort: "high" } }
    expect(
      valuesOf(
        expectedOptions(known, start, { effort: "max", model: "gone", x: "1" })
      )
    ).toEqual({ model: "opus", effort: "max" })
    expect(
      valuesOf(expectedOptions(known, null, { model: "haiku", web: "true" }))
    ).toEqual({ model: "haiku", web: true })
  })

  it("reads a mode among the options from where it is recorded", () => {
    const mode = select("mode", "", ["auto", "plan"], "mode")
    const values = { mode: "plan", options: { model: "opus" } }
    expect(
      valuesOf(
        expectedOptions({ ...known, options: [mode], others: [] }, values)
      )
    ).toEqual({ mode: "plan" })
  })
})

describe("expectedModes", () => {
  it("is on the first pick that is one of them", () => {
    expect(expectedModes(known, null, "yolo", "plan", "auto")).toEqual({
      current_mode_id: "plan",
      available_modes: known.modes,
    })
  })

  it("is nothing when none is known, as one always reads as picked", () => {
    expect(expectedModes(known, null, undefined)).toBeNull()
  })
})

describe("optionsWithPicks", () => {
  it("lays over what the options offer, and leaves the rest as it is", () => {
    const options = [
      select("model", "opus", ["opus", "haiku"]),
      toggle("web", false),
    ]
    const picked = optionsWithPicks(options, { model: "haiku", web: "maybe" })
    expect(valuesOf(picked)).toEqual({ model: "haiku", web: false })
    expect(picked[1]).toBe(options[1])
  })
})

describe("settingValuesOf", () => {
  it("reads what a session is set to, in the form picks are made in", () => {
    expect(
      settingValuesOf({ current_mode_id: "auto", available_modes: [] }, [
        select("model", "opus", ["opus"]),
        select("agent", "", ["a"]),
        toggle("web", false),
      ])
    ).toEqual({ mode: "auto", options: { model: "opus", web: "false" } })
    expect(settingValuesOf(null, null)).toEqual({ mode: null, options: {} })
  })
})
