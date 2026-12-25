import { describe, expect, it } from "vitest"

import {
  AGENT_SETTINGS_SECTION_IDS,
  AGENT_SETTINGS_SECTIONS,
  agentSettingsSectionsFor,
  usesGenericEditor,
} from "./registry"

const ids = (...args: Parameters<typeof agentSettingsSectionsFor>) =>
  agentSettingsSectionsFor(...args).map((section) => section.id)

describe("the agent settings section registry", () => {
  it("lists every section once, in DESIGN §8.5's order", () => {
    expect(AGENT_SETTINGS_SECTIONS.map((section) => section.id)).toEqual([
      "overview",
      "accounts",
      "provider",
      "defaults",
      "instructions",
      "tools",
      "trust",
      "advanced",
    ])
    expect(AGENT_SETTINGS_SECTION_IDS).toEqual(
      AGENT_SETTINGS_SECTIONS.map((section) => section.id)
    )
    for (const section of AGENT_SETTINGS_SECTIONS) {
      expect(section.titleKey).toBe(`sections.${section.id}`)
    }
  })

  it("folds only Advanced, and lets only Accounts bring its own heading", () => {
    expect(
      AGENT_SETTINGS_SECTIONS.filter((s) => s.collapsedByDefault).map(
        (s) => s.id
      )
    ).toEqual(["advanced"])
    expect(
      AGENT_SETTINGS_SECTIONS.filter((s) => s.ownHeading).map((s) => s.id)
    ).toEqual(["accounts"])
  })

  it("gives an agent with an instructions file every section", () => {
    expect(
      ids("claude_code", { instructionsFile: "/home/u/.claude/CLAUDE.md" })
    ).toEqual([...AGENT_SETTINGS_SECTION_IDS])
  })

  it("shows Instructions only where there is a file to edit", () => {
    expect(ids("claude_code")).not.toContain("instructions")
    expect(ids("claude_code", { instructionsFile: null })).not.toContain(
      "instructions"
    )
    expect(ids("gemini", { instructionsFile: "/u/.gemini/GEMINI.md" })).toEqual(
      expect.arrayContaining(["instructions"])
    )
  })

  it("shows Defaults for the agents whose session defaults Codeg edits", () => {
    for (const kind of [
      "claude_code",
      "codex",
      "gemini",
      "cline",
      "open_code",
      "grok",
      "hermes",
      "deepseek",
    ] as const) {
      expect(ids(kind)).toContain("defaults")
    }
    // Agents whose own panel holds everything, and custom agents.
    for (const kind of ["kiro", "trae", "zcode", "custom:goose"] as const) {
      expect(ids(kind)).not.toContain("defaults")
    }
  })

  it("keeps the order whatever is left out", () => {
    expect(ids("kiro")).toEqual([
      "overview",
      "accounts",
      "provider",
      "tools",
      "trust",
      "advanced",
    ])
  })

  it("puts Claude Code on the generic editor, and no own-panel or custom agent", () => {
    expect(usesGenericEditor("claude_code")).toBe(true)
    expect(usesGenericEditor("codex")).toBe(false)
    expect(usesGenericEditor("kiro")).toBe(false)
    expect(usesGenericEditor("custom:goose")).toBe(false)
  })
})
