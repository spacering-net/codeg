import { describe, expect, it } from "vitest"

import type { InstanceSummary } from "@/lib/agent-contract"

import {
  instanceChoices,
  instanceOf,
  reconcileInstancePick,
} from "./instance-choices"

const CLAUDE: InstanceSummary = { id: "claude_code", name: "", enabled: true }
const WORK: InstanceSummary = {
  id: "claude_code@work",
  name: "Work",
  color: "#2563eb",
  enabled: true,
  account_mode: "separate_folder",
}
const SIDE: InstanceSummary = {
  id: "claude_code@side",
  name: "",
  enabled: true,
  account_mode: "share_history",
}
const OFF: InstanceSummary = {
  id: "claude_code@old",
  name: "Old",
  account_mode: "preset",
}
const GONE: InstanceSummary = {
  id: "claude_code@gone",
  name: "Gone",
  enabled: true,
  removed_at: "2026-12-20T10:00:00Z",
}
const CODEX: InstanceSummary = { id: "codex", name: "Codex", enabled: true }
const CODEX_WORK: InstanceSummary = {
  id: "codex@work",
  name: "Codex work",
  enabled: true,
}

const ids = (choices: ReturnType<typeof instanceChoices>) =>
  choices.options.map((choice) => choice.id)

describe("instanceOf", () => {
  it("reads absent, empty and another agent's account as the kind's default", () => {
    expect(instanceOf("claude_code", undefined)).toBe("claude_code")
    expect(instanceOf("claude_code", null)).toBe("claude_code")
    expect(instanceOf("claude_code", "")).toBe("claude_code")
    expect(instanceOf("claude_code", "codex@work")).toBe("claude_code")
    expect(instanceOf("claude_code", "claude_code@work")).toBe(
      "claude_code@work"
    )
  })
})

describe("instanceChoices", () => {
  it("shows nothing before the accounts are read", () => {
    const choices = instanceChoices("claude_code", null, "claude_code@work")
    expect(choices.shown).toBe(false)
    expect(choices.options).toEqual([])
    expect(choices.selected).toBe("claude_code@work")
  })

  it("is hidden while the kind has a single account", () => {
    const choices = instanceChoices(
      "claude_code",
      [CLAUDE, CODEX, CODEX_WORK],
      null
    )
    expect(choices.shown).toBe(false)
    expect(ids(choices)).toEqual(["claude_code"])
    // No row at all for the default one: it is still offered, by its name.
    expect(instanceChoices("gemini", [CLAUDE], null).options).toMatchObject([
      { id: "gemini", isDefault: true, name: "Gemini CLI" },
    ])
  })

  it("is shown with two: the default one first, named after its agent, then the added ones in their order", () => {
    const choices = instanceChoices(
      "claude_code",
      [WORK, CODEX, SIDE, CLAUDE],
      null
    )
    expect(choices.shown).toBe(true)
    expect(choices.selected).toBe("claude_code")
    expect(choices.options).toEqual([
      {
        id: "claude_code",
        name: "Claude Code",
        color: null,
        isDefault: true,
        off: false,
        removed: false,
      },
      {
        id: "claude_code@work",
        name: "Work",
        color: "#2563eb",
        isDefault: false,
        off: false,
        removed: false,
      },
      // No name: its slug.
      {
        id: "claude_code@side",
        name: "side",
        color: null,
        isDefault: false,
        off: false,
        removed: false,
      },
    ])
  })

  it("leaves out an account turned off unless it is the one held", () => {
    expect(ids(instanceChoices("claude_code", [CLAUDE, OFF], null))).toEqual([
      "claude_code",
    ])
    const held = instanceChoices("claude_code", [CLAUDE, OFF], OFF.id)
    expect(held.shown).toBe(true)
    expect(held.options[1]).toMatchObject({ id: OFF.id, off: true })
  })

  it("shows a stored account that no longer exists as removed, with the default offered", () => {
    for (const listed of [[CLAUDE], [CLAUDE, GONE]]) {
      const choices = instanceChoices("claude_code", listed, GONE.id)
      expect(choices.shown).toBe(true)
      expect(choices.selected).toBe(GONE.id)
      expect(choices.options).toEqual([
        expect.objectContaining({ id: "claude_code", isDefault: true }),
        expect.objectContaining({ id: GONE.id, removed: true, name: "" }),
      ])
    }
  })
})

describe("reconcileInstancePick", () => {
  it("keeps nothing picked as nothing", () => {
    expect(reconcileInstancePick("claude_code", null)).toBeNull()
  })

  it("keeps a pick of the kind's, whatever became of the account", () => {
    expect(reconcileInstancePick("claude_code", "claude_code")).toBe(
      "claude_code"
    )
    const pick = reconcileInstancePick("claude_code", GONE.id)
    expect(pick).toBe(GONE.id)
    // Shown as removed, not as the default account.
    const choices = instanceChoices("claude_code", [CLAUDE, WORK], pick)
    expect(choices.selected).toBe(GONE.id)
    expect(choices.options[choices.options.length - 1]).toMatchObject({
      id: GONE.id,
      removed: true,
    })
  })

  it("never keeps another agent's account: the kind shown's default", () => {
    expect(reconcileInstancePick("claude_code", CODEX_WORK.id)).toBe(
      "claude_code"
    )
    expect(reconcileInstancePick("claude_code", "codex")).toBe("claude_code")
  })
})
