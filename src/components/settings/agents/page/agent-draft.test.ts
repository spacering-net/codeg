import { describe, expect, it } from "vitest"

import type { AcpAgentInfo } from "@/lib/types"

import { discardDraft, draftChanged } from "./agent-draft"
import { buildAgentDraft } from "./build-agent-draft"

function geminiAgent(): AcpAgentInfo {
  return {
    agent_type: "gemini",
    skills_capable: true,
    registry_id: "gemini",
    registry_version: "0.60.0",
    supports_custom_version: true,
    name: "Gemini CLI",
    description: "",
    available: true,
    distribution_type: "npx",
    is_acp_adapter: false,
    custom_source: null,
    enabled: true,
    sort_order: 0,
    installed_version: "0.60.0",
    host_tools_agent_mode: false,
    env: { KEEP: "1" },
    config_json: null,
    config_file_path: null,
    system_instructions_file_path: "/u/.gemini/GEMINI.md",
    system_instructions_content: "# Saved",
    codex_auth_json: null,
    cline_secrets_json: null,
    codex_config_toml: null,
    codex_model_catalog: null,
    codex_sandbox_settings: null,
    grok_config_toml: null,
    grok_settings: null,
    hermes_config_yaml: null,
    cursor_cli_config_json: null,
    cursor_settings: null,
    model_provider_id: null,
    icon_url: null,
  }
}

describe("draftChanged — what the save bar calls unsaved", () => {
  const saved = buildAgentDraft(geminiAgent())

  it("is clean for the draft as built, and for an equal copy", () => {
    expect(draftChanged(saved, saved)).toBe(false)
    expect(draftChanged(structuredClone(saved), structuredClone(saved))).toBe(
      false
    )
  })

  it("sees a moved field, a moved list entry and a moved flag", () => {
    expect(draftChanged({ ...saved, envText: "KEEP=2" }, saved)).toBe(true)
    expect(
      draftChanged(
        { ...saved, claudePickerModels: [...saved.claudePickerModels, "x"] },
        saved
      )
    ).toBe(true)
    expect(draftChanged({ ...saved, enabled: !saved.enabled }, saved)).toBe(
      true
    )
  })

  it("ignores the values a draft was read with", () => {
    expect(
      draftChanged(
        {
          ...saved,
          codexConfigTomlBaseline: "other",
          grokCustomReasoningEffortsBaseline: ["high"],
        },
        saved
      )
    ).toBe(false)
  })

  it("holds the instructions against the file, not the saved copy", () => {
    expect(
      draftChanged({ ...saved, systemInstructionsText: "# Typed" }, saved)
    ).toBe(true)
    // Saved since: the text and its baseline agree again.
    expect(
      draftChanged(
        {
          ...saved,
          systemInstructionsText: "# Typed",
          systemInstructionsBaseline: "# Typed",
        },
        saved
      )
    ).toBe(false)
    // Without a saved copy only the instructions count.
    expect(draftChanged({ ...saved, envText: "X=1" })).toBe(false)
  })
})

describe("discardDraft", () => {
  const saved = buildAgentDraft(geminiAgent())

  it("puts every field back, the instructions to what the file holds", () => {
    const edited = {
      ...saved,
      envText: "KEEP=2",
      systemInstructionsText: "# Typed",
    }
    const restored = discardDraft(edited, saved)
    expect(restored.envText).toBe(saved.envText)
    expect(restored.systemInstructionsText).toBe("# Saved")
    expect(draftChanged(restored, saved)).toBe(false)
  })

  it("keeps the draft's own baselines", () => {
    const edited = {
      ...saved,
      envText: "KEEP=2",
      systemInstructionsBaseline: "# Newer on disk",
      systemInstructionsText: "# Newer on disk",
      codexConfigTomlBaseline: "newer",
    }
    const restored = discardDraft(edited, saved)
    expect(restored.envText).toBe(saved.envText)
    expect(restored.systemInstructionsBaseline).toBe("# Newer on disk")
    expect(restored.systemInstructionsText).toBe("# Newer on disk")
    expect(restored.codexConfigTomlBaseline).toBe("newer")
  })
})
