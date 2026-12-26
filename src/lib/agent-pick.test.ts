import { describe, expect, it } from "vitest"

import { agentPickKind, agentPickOf, agentPickSource } from "./agent-pick"

describe("agentPickKind", () => {
  it("is the agent of a pick, with a source or without", () => {
    expect(agentPickKind("codex")).toBe("codex")
    expect(agentPickKind("codex@work")).toBe("codex")
    expect(agentPickKind("codex@own")).toBe("codex")
    expect(agentPickKind("custom:my-agent@alt")).toBe("custom:my-agent")
  })
})

describe("a pick and its source", () => {
  it("read back as they were written", () => {
    for (const [pick, source] of [
      ["codex", null],
      ["codex@own", "codex"],
      ["codex@work", "codex@work"],
    ] as const) {
      expect(agentPickSource(pick), pick).toBe(source)
      expect(agentPickOf("codex", source), pick).toBe(pick)
    }
  })

  it("never fix another agent's source", () => {
    expect(agentPickOf("codex", "claude_code@work")).toBe("codex")
    expect(agentPickOf("codex", "claude_code")).toBe("codex")
    expect(agentPickOf("codex", undefined)).toBe("codex")
  })
})
