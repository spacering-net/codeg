import { describe, expect, it } from "vitest"

import { agentPickKind, storedAgentPick } from "./agent-pick"

describe("agentPickKind", () => {
  it("is the agent of a pick, with an account or without", () => {
    expect(agentPickKind("codex")).toBe("codex")
    expect(agentPickKind("codex@work")).toBe("codex")
    expect(agentPickKind("custom:my-agent@alt")).toBe("custom:my-agent")
  })
})

describe("storedAgentPick", () => {
  it("names the account kept beside its agent", () => {
    expect(storedAgentPick("codex", "codex@work")).toBe("codex@work")
    expect(storedAgentPick("codex", null)).toBe("codex")
    expect(storedAgentPick("codex", undefined)).toBe("codex")
  })

  it("never names another agent's account, nor one with no agent", () => {
    expect(storedAgentPick("codex", "claude_code@work")).toBe("codex")
    expect(storedAgentPick(null, "codex@work")).toBeNull()
  })
})
