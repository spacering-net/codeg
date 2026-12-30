import { describe, expect, it } from "vitest"

import {
  testKinds,
  testSource,
  testSources,
} from "@/components/agents/source-picker/test-fixtures"
import type { SourceSummary } from "@/lib/agent-contract"

import {
  allOf,
  hasSourceChoice,
  limitedAgents,
  withLimit,
  withTick,
} from "./folder-connections"

const OWN = testSource("claude_code", "Own")
const WORK = testSource("claude_code@work", "Work")
const OFF = testSource("claude_code@off", "Off", { enabled: false })
const CODEX = testSource("codex", "Codex")

const label = (_kind: string, source: SourceSummary) => source.name ?? ""

describe("hasSourceChoice", () => {
  it("needs one agent with two sources turned on", () => {
    expect(hasSourceChoice(null)).toBe(false)
    expect(hasSourceChoice(testKinds(OWN, OFF, CODEX))).toBe(false)
    expect(hasSourceChoice(testKinds(OWN, WORK, CODEX))).toBe(true)
  })
})

describe("limitedAgents", () => {
  it("lists the agents with something to choose, limited by nothing", () => {
    const agents = limitedAgents(testKinds(OWN, WORK, OFF, CODEX), {}, label)
    expect(agents.map(({ kind }) => kind)).toEqual(["claude_code"])
    expect(agents[0]!.allowed).toBeNull()
    expect(allOf(agents[0]!)).toEqual([OWN.id, WORK.id])
  })

  it("keeps a limit in sight whatever became of its sources", () => {
    const [agent] = limitedAgents(
      testKinds(CODEX),
      { codex: ["codex@gone"] },
      label
    )
    expect(agent!.allowed).toEqual(["codex@gone"])
    expect(agent!.options).toMatchObject([
      { id: "codex", removed: false },
      { id: "codex@gone", removed: true },
    ])
  })

  it("takes the agent's own settings for the source they are the same as", () => {
    const kinds = [
      testSources("claude_code", [WORK, { ...OFF, enabled: true }], {
        own_as: WORK.id,
      }),
    ]
    const [agent] = limitedAgents(
      kinds,
      { claude_code: ["claude_code", WORK.id] },
      label
    )
    expect(agent!.allowed).toEqual([WORK.id])
  })
})

describe("changing a limit", () => {
  const [agent] = limitedAgents(
    testKinds(OWN, WORK),
    { claude_code: [WORK.id] },
    label
  )

  it("ticks and unticks one, in the order listed", () => {
    expect(withTick(agent!, OWN.id, true)).toEqual([OWN.id, WORK.id])
    expect(withTick(agent!, WORK.id, false)).toEqual([])
  })

  it("is lifted with none ticked, the other agents' left alone", () => {
    const limits = { claude_code: [WORK.id], codex: ["codex"] }
    expect(withLimit(limits, "claude_code", [])).toEqual({ codex: ["codex"] })
    expect(withLimit(limits, "claude_code", [OWN.id])).toEqual({
      claude_code: [OWN.id],
      codex: ["codex"],
    })
  })
})
