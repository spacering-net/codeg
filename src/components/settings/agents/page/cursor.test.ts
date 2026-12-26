import { describe, expect, it } from "vitest"

import type { CursorModelEntry } from "@/lib/cursor-model-variants"

import {
  cursorFamilies,
  cursorModelIn,
  cursorModelWith,
  parseCursorRules,
} from "./cursor"

function entry(id: string, label = id, isDefault = false): CursorModelEntry {
  return { id, label, isDefault }
}

const MODELS = [
  entry("claude-opus-5-low"),
  entry("claude-opus-5-high"),
  entry("claude-opus-5-high-fast"),
  entry("claude-opus-5-thinking-high"),
  entry("claude-opus-5-thinking-max"),
  entry("gpt-5.3-codex-high"),
  entry("gpt-5.3-codex-medium", "gpt-5.3-codex-medium", true),
  entry("composer-2.5"),
]

function family(base: string, model = "") {
  return cursorFamilies(MODELS, model).find((item) => item.base === base)!
}

describe("cursorFamilies", () => {
  it("groups the account's models by what they are variants of", () => {
    expect(cursorFamilies(MODELS, "").map(({ base }) => base)).toEqual([
      "claude-opus-5",
      "gpt-5.3-codex",
      "composer-2.5",
    ])
  })

  it("still shows a model the account doesn't list", () => {
    const [first] = cursorFamilies(MODELS, "retired-model")
    expect(first.base).toBe("retired-model")
    expect(first.members[0].entry.id).toBe("retired-model")
    // Before the CLI has answered it is all there is.
    expect(cursorFamilies([], "retired-model")).toHaveLength(1)
    expect(cursorFamilies([], "")).toEqual([])
  })
})

describe("cursorModelIn", () => {
  it("opens another model on the account's default of it", () => {
    expect(cursorModelIn(family("gpt-5.3-codex"), "")).toBe(
      "gpt-5.3-codex-medium"
    )
  })

  it("takes the effort along where the model has it", () => {
    expect(
      cursorModelIn(family("gpt-5.3-codex"), "claude-opus-5-thinking-high")
    ).toBe("gpt-5.3-codex-high")
    expect(cursorModelIn(family("composer-2.5"), "claude-opus-5-low")).toBe(
      "composer-2.5"
    )
  })
})

describe("cursorModelWith", () => {
  const opus = family("claude-opus-5")

  it("changes one part and keeps the rest", () => {
    expect(cursorModelWith(opus, "claude-opus-5-high", { fast: true })).toBe(
      "claude-opus-5-high-fast"
    )
  })

  it("holds the part just picked when the combination doesn't exist", () => {
    // Max exists with thinking alone.
    expect(cursorModelWith(opus, "claude-opus-5-high", { effort: "max" })).toBe(
      "claude-opus-5-thinking-max"
    )
    // Low doesn't have it.
    expect(cursorModelWith(opus, "claude-opus-5-low", { thinking: true })).toBe(
      "claude-opus-5-thinking-high"
    )
  })
})

describe("parseCursorRules", () => {
  it("reads one rule per line and skips empty lines", () => {
    expect(parseCursorRules("Shell(ls)\n\n  Read(src/**)  \n")).toEqual([
      "Shell(ls)",
      "Read(src/**)",
    ])
    expect(parseCursorRules(" \n")).toEqual([])
  })
})
