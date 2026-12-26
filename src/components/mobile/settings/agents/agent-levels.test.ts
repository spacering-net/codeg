import { describe, expect, it } from "vitest"

import { agentLevelsOf, sourceSub } from "./agent-levels"

describe("agentLevelsOf", () => {
  it("reads the agents, an agent and one of its sources", () => {
    expect(agentLevelsOf(null)).toEqual({ kind: null, source: null })
    expect(agentLevelsOf("codex")).toEqual({ kind: "codex", source: null })
    expect(agentLevelsOf(sourceSub("codex", "codex@work"))).toEqual({
      kind: "codex",
      source: "codex@work",
    })
  })

  it("keeps what an agent the user added is called", () => {
    expect(
      agentLevelsOf(sourceSub("custom:goose", "custom:goose@home"))
    ).toEqual({ kind: "custom:goose", source: "custom:goose@home" })
  })
})
