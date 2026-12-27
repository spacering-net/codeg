import { describe, expect, it } from "vitest"

import {
  testSource,
  testSources,
} from "@/components/agents/source-picker/test-fixtures"
import type { NoSource, PickOutcome } from "@/lib/agent-contract"

import { sourceNeedOf } from "./source-need"

const CODEX = testSources("codex", [
  testSource("codex@work", "Work"),
  testSource("codex@home", "Home", { enabled: false }),
  testSource("codex@glm", "GLM", { source_type: "provider" }),
])
const none = (why: NoSource): PickOutcome => ({ type: "no_source", why })

type Composer = Omit<Parameters<typeof sourceNeedOf>[0], "current">
const needOf = (composer: Partial<Composer>, current = CODEX) =>
  sourceNeedOf({
    current,
    source: null,
    hold: null,
    held: true,
    preview: null,
    limits: null,
    ...composer,
  })

describe("what is missing to send", () => {
  it("is nothing while something can be sent, or nothing is known", () => {
    expect(needOf({ held: false, source: "codex@work" })).toBeNull()
    expect(
      sourceNeedOf({
        current: null,
        source: null,
        hold: null,
        held: true,
        preview: none({ type: "not_set_up" }),
        limits: null,
      })
    ).toBeNull()
    expect(needOf({})).toBeNull()
  })

  it("is a connection where there is none, whatever was picked", () => {
    const empty = testSources("codex", [])
    expect(needOf({ source: "codex@work", hold: "removed" }, empty)).toEqual({
      type: "none",
    })
    expect(needOf({ preview: none({ type: "not_set_up" }) })).toEqual({
      type: "none",
    })
  })

  it("is another one when the one in use is gone", () => {
    expect(needOf({ source: "codex@home", hold: "turned_off" })).toEqual({
      type: "gone",
      instance: "codex@home",
      because: "turned_off",
    })
  })

  it("is the user's word where none may be used without", () => {
    expect(
      needOf({ preview: { type: "ask_user", candidates: ["codex@work"] } })
    ).toEqual({ type: "ask", sources: ["codex@work"] })
  })

  it("is told by why nothing can be picked", () => {
    const why = (reason: NoSource) => needOf({ preview: none(reason) })
    expect(why({ type: "all_off" })).toEqual({
      type: "all_off",
      sources: ["codex@work", "codex@home", "codex@glm"],
    })
    // The ones turned on that can be let in again from here.
    const ownKey = testSource("codex", "", { by_key: true })
    const withOwn = testSources("codex", [ownKey, ...CODEX.sources])
    const preview = none({ type: "sign_in_needed" })
    expect(needOf({ preview }, withOwn)).toEqual({
      type: "signed_out",
      sources: ["codex@work", "codex@glm"],
      limited: false,
    })
    // Nor one that works, but not in this folder.
    expect(needOf({ preview, limits: ["codex"] }, withOwn)).toEqual({
      type: "signed_out",
      sources: [],
      limited: true,
    })
    expect(
      why({
        type: "all_out",
        instance: "codex@work",
        earliest: "2026-12-26T14:00:00Z",
      })
    ).toEqual({
      type: "all_out",
      first: "codex@work",
      at: "2026-12-26T14:00:00Z",
    })
    expect(why({ type: "not_in_this_folder" })).toEqual({
      type: "not_in_this_folder",
    })
    expect(why({ type: "no_model", model: "gpt-6" })).toEqual({
      type: "unusable",
    })
  })
})
