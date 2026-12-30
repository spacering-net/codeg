import { describe, expect, it } from "vitest"

import type { KindSources, SourceSummary } from "@/lib/agent-contract"

import {
  conversationSourceOf,
  sourceChoices,
  sourceOfKind,
  sourceOptions,
} from "./source-choices"
import { testSource, testSources } from "./test-fixtures"

const OWN = testSource("claude_code")
const WORK = testSource("claude_code@work", "Work", { color: "#2563eb" })
const OFF = testSource("claude_code@old", "Old", { enabled: undefined })
const GONE = testSource("claude_code@gone", "Gone", {
  removed_at: "2026-12-20T10:00:00Z",
})

const claude = (sources: SourceSummary[], more?: Partial<KindSources>) =>
  testSources("claude_code", sources, more)
const label = (source: SourceSummary) => source.name || source.source_type
const choices = (current: KindSources | null, value: string | null = null) =>
  sourceChoices(current, value, label)
const ids = (of: ReturnType<typeof choices>) => of.options.map(({ id }) => id)

describe("sourceOfKind", () => {
  it("reads none, and another agent's, as by the rules", () => {
    expect(sourceOfKind("claude_code", undefined)).toBeNull()
    expect(sourceOfKind("claude_code", "")).toBeNull()
    expect(sourceOfKind("claude_code", "codex@work")).toBeNull()
    // The bare kind is a source like any other: the agent's own settings.
    expect(sourceOfKind("claude_code", "claude_code")).toBe("claude_code")
  })
})

describe("conversationSourceOf", () => {
  it("is the agent's own settings for a conversation that names none", () => {
    expect(conversationSourceOf("claude_code", null)).toBe("claude_code")
    expect(conversationSourceOf("claude_code", "codex@work")).toBe(
      "claude_code"
    )
    expect(conversationSourceOf("claude_code", WORK.id)).toBe(WORK.id)
  })
})

describe("sourceOptions", () => {
  it("adds the held ones that are off in their place, the gone ones last", () => {
    const current = claude([OFF, OWN, WORK], { removed: [GONE] })
    expect(sourceOptions(current, [], label).map(({ id }) => id)).toEqual([
      OWN.id,
      WORK.id,
    ])
    expect(sourceOptions(current, [GONE.id, OFF.id], label)).toMatchObject([
      { id: OFF.id, off: true, removed: false },
      { id: OWN.id },
      { id: WORK.id },
      { id: GONE.id, off: false, removed: true },
    ])
  })
})

describe("sourceChoices", () => {
  it("shows nothing before they are read, and keeps the value", () => {
    expect(choices(null, WORK.id)).toEqual({
      options: [],
      selected: WORK.id,
      shown: false,
    })
  })

  it("is hidden with one source or none", () => {
    expect(choices(claude([])).shown).toBe(false)
    expect(choices(claude([OWN])).shown).toBe(false)
    expect(choices(claude([OWN]), OWN.id).shown).toBe(false)
    // One that is off is nothing to choose.
    expect(choices(claude([OWN, OFF])).shown).toBe(false)
  })

  it("lists the ones turned on, in their order", () => {
    const two = choices(claude([WORK, OWN, OFF]))
    expect(two.shown).toBe(true)
    expect(two.selected).toBeNull()
    expect(two.options).toEqual([
      {
        id: WORK.id,
        name: "Work",
        color: "#2563eb",
        off: false,
        removed: false,
      },
      { id: OWN.id, name: "own", color: null, off: false, removed: false },
    ])
  })

  it("keeps showing one that is held and can't be used", () => {
    const off = choices(claude([OWN, OFF]), OFF.id)
    expect(off.shown).toBe(true)
    expect(off.options[1]).toMatchObject({ id: OFF.id, off: true })
    const removed = choices(claude([OWN], { removed: [GONE] }), GONE.id)
    expect(removed.shown).toBe(true)
    expect(removed.options[1]).toMatchObject({ name: "Gone", removed: true })
    const unknown = choices(claude([OWN]), "claude_code@never")
    expect(unknown.options[1]).toMatchObject({
      id: "claude_code@never",
      removed: true,
    })
  })

  it("holds the source that stands for the agent's own settings", () => {
    const current = claude([WORK, { ...OFF, enabled: true }], {
      own_as: WORK.id,
    })
    const fixed = choices(current, "claude_code")
    expect(fixed.selected).toBe(WORK.id)
    expect(ids(fixed)).toEqual([WORK.id, OFF.id])
  })

  it("takes another agent's source for none", () => {
    expect(choices(claude([OWN, WORK]), "codex@work").selected).toBeNull()
  })
})
