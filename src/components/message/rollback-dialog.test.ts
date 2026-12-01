import { describe, expect, it } from "vitest"
import { isRollbackSupportedAgent } from "./rollback-dialog"

describe("isRollbackSupportedAgent", () => {
  it("enables rollback exclusively for Claude Code and Antigravity", () => {
    expect(isRollbackSupportedAgent("claude_code")).toBe(true)
    expect(isRollbackSupportedAgent("antigravity")).toBe(true)

    expect(isRollbackSupportedAgent("codex")).toBe(false)
    expect(isRollbackSupportedAgent("open_code")).toBe(false)
    expect(isRollbackSupportedAgent("grok")).toBe(false)
    expect(isRollbackSupportedAgent("gemini")).toBe(false)
    expect(isRollbackSupportedAgent("zcode")).toBe(false)
    expect(isRollbackSupportedAgent("cline")).toBe(false)
    expect(isRollbackSupportedAgent("custom:my-agent")).toBe(false)
    expect(isRollbackSupportedAgent(null)).toBe(false)
    expect(isRollbackSupportedAgent(undefined)).toBe(false)
  })
})
