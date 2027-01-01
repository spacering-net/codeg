import { describe, expect, it } from "vitest"

import {
  buildOptionRows,
  type OptionRow,
} from "@/components/settings/agent-options-editor"
import type { SessionConfigOptionInfo } from "@/lib/types"

import {
  knownOptionsFor,
  mentionLabel,
  mentionRows,
  offeredPicks,
  valuesBeside,
  withPick,
} from "./agent-mention-options"

function select(
  id: string,
  category: string | null,
  values: string[],
  levels: Record<string, string[]> = {}
): SessionConfigOptionInfo {
  return {
    id,
    name: id,
    category,
    kind: {
      type: "select",
      current_value: "",
      options: values.map((value) => ({
        value,
        name: value.toUpperCase(),
        ...(levels[value]
          ? { reasoning_efforts: { values: levels[value] } }
          : {}),
      })),
      groups: [],
    },
  }
}

function toggle(id: string, category: string | null): SessionConfigOptionInfo {
  return {
    id,
    name: id,
    category,
    kind: { type: "boolean", current_value: false },
  }
}

const plainWords = {
  modes: <T>(modes: T) => modes,
  configOption: <T>(option: T) => option,
} as unknown as Parameters<typeof buildOptionRows>[1]

const rowsOf = (options: SessionConfigOptionInfo[]): OptionRow[] =>
  buildOptionRows({ modes: null, config_options: options }, plainWords)

const MODEL = select("model", "model", ["a", "b", "c"], {
  a: ["low", "high"],
  b: ["low"],
})
const EFFORT = select("effort", "thought_level", ["low", "high"])
const SPEED = select("fast-mode", "speed", ["off", "fast"])
const TOGGLES = { on: "On", off: "Off" }

describe("what can be picked for a mentioned agent", () => {
  it("is all an agent can be set to, in the order it is set in", () => {
    const rows = mentionRows(
      rowsOf([
        select("sandbox", null, ["on", "off"]),
        toggle("allow_all", null),
        select("provider", null, ["x", "y"]),
        select("mode", "mode", ["ask", "full"]),
        SPEED,
        MODEL,
        EFFORT,
        select("agent", null, ["default", "mine"]),
      ])
    )
    expect(rows.map((row) => row.id)).toEqual([
      "provider",
      "model",
      "effort",
      "mode",
      "sandbox",
      "allow_all",
      "fast-mode",
      "agent",
    ])
  })

  it("leaves out what the agent doesn't have", () => {
    expect(
      mentionRows(rowsOf([MODEL, select("effort", "thought_level", [])])).map(
        (row) => row.id
      )
    ).toEqual(["model"])
  })
})

describe("picking", () => {
  const rows = mentionRows(
    rowsOf([select("provider", null, ["x", "y"]), MODEL, EFFORT, SPEED])
  )
  const row = (id: string) => rows.find((one) => one.id === id)!

  it("keeps the order the options are set in", () => {
    let picks = withPick(rows, [], row("effort"), "high", null)
    picks = withPick(rows, picks, row("model"), "a", null)
    expect(picks).toEqual([
      ["model", "a"],
      ["effort", "high"],
    ])
  })

  it("takes back a level the picked model lacks", () => {
    const picks = [
      ["model", "a"],
      ["effort", "high"],
      ["fast-mode", "fast"],
    ] as const
    expect(withPick(rows, picks, row("model"), "b", null)).toEqual([
      ["model", "b"],
      ["fast-mode", "fast"],
    ])
    // A model with no levels, by the agent's own word.
    expect(withPick(rows, picks, row("model"), "c", null)).toEqual([
      ["model", "c"],
      ["fast-mode", "fast"],
    ])
    // Back on the default, which may lack it as well.
    expect(withPick(rows, picks, row("model"), null, "b")).toEqual([
      ["fast-mode", "fast"],
    ])
    expect(withPick(rows, picks, row("model"), null, "a")).toEqual([
      ["effort", "high"],
      ["fast-mode", "fast"],
    ])
  })

  it("starts over with another provider", () => {
    expect(
      withPick(
        rows,
        [
          ["provider", "x"],
          ["model", "a"],
          ["effort", "high"],
        ],
        row("provider"),
        "y",
        null
      )
    ).toEqual([["provider", "y"]])
  })

  it("replaces a pick the link names by another word for it", () => {
    const pi = mentionRows(
      rowsOf([MODEL, select("thought_level", "thought_level", ["low", "high"])])
    )
    expect(withPick(pi, [["effort", "low"]], pi[1], "high", null)).toEqual([
      ["thought_level", "high"],
    ])
  })

  it("keeps only what is offered once that is known", () => {
    expect(
      offeredPicks(rows, [
        ["model", "a"],
        ["effort", "max"],
        ["gone", "1"],
      ])
    ).toEqual([["model", "a"]])
  })
})

describe("what the mention reads as", () => {
  const rows = mentionRows(
    rowsOf([MODEL, EFFORT, SPEED, toggle("turbo", "speed")])
  )

  it("is the name and each pick, and the name alone without any", () => {
    const one = mentionLabel(
      "Codex",
      [],
      rows,
      [
        ["model", "a"],
        ["effort", "high"],
      ],
      TOGGLES
    )
    expect(one).toBe("Codex · A · HIGH")
    const two = mentionLabel(
      one,
      [["model", "a"]],
      rows,
      [["fast-mode", "off"]],
      TOGGLES
    )
    expect(two).toBe("Codex · OFF")
    expect(mentionLabel(two, [["effort", "x"]], rows, [], TOGGLES)).toBe(
      "Codex"
    )
  })

  it("names the option of a value that is only on or off", () => {
    const label = (value: string) =>
      mentionLabel("Codex", [], rows, [["turbo", value]], TOGGLES)
    expect(label("true")).toBe("Codex · turbo")
    expect(label("false")).toBe("Codex · turbo: Off")
  })
})

describe("what is remembered of an agent", () => {
  const known = {
    modes: [],
    options: [MODEL],
    others: [EFFORT],
    starts: [],
    prompt: null,
  }
  const effortOn = (model: string | null, picked = false) => {
    const effort = knownOptionsFor(known, model, picked).find(
      (option) => option.id === "effort"
    )
    return effort?.kind.type === "select"
      ? effort.kind.options.map((option) => option.value)
      : null
  }

  it("has the levels of the model it is for", () => {
    expect(effortOn("a")).toEqual(["low", "high"])
    expect(effortOn("b")).toEqual(["low"])
    expect(effortOn("c")).toBeNull()
    expect(effortOn(null)).toBeNull()
  })

  it("has all levels where the models don't name theirs", () => {
    const untold = {
      ...known,
      options: [select("model", "model", ["a", "b"])],
    }
    expect(knownOptionsFor(untold, "b", true)).toContain(EFFORT)
    expect(knownOptionsFor(untold, "b", false)).not.toContain(EFFORT)
  })
})

it("drops what went by another provider or model", () => {
  const values = { provider: "x", model: "a", effort: "high" }
  expect(valuesBeside(values, {})).toEqual(values)
  expect(valuesBeside(values, { effort: "low" })).toEqual(values)
  expect(valuesBeside(values, { model: "b" })).toEqual({
    provider: "x",
    model: "a",
  })
  expect(valuesBeside(values, { provider: "y" })).toEqual({ provider: "x" })
})
