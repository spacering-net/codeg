import { describe, expect, it } from "vitest"

import {
  applyClaudeProviderToConfigText,
  bindingModelOf,
  buildCodexSandboxConfig,
  codexSandboxBaselineOf,
  codexSandboxSaveConfig,
  buildGrokSaveOptions,
  buildGrokStructuredConfig,
  buildMergeConfigPayload,
  buildAcpAdapterCheck,
  buildVersionCheck,
  canCheckLatestRelease,
  claudeThinkingSummariesEnabled,
  compareReleaseVersion,
  configTextForClaudeSave,
  extractCodexImportantValues,
  getAgentChecks,
  GROK_REASONING_EFFORT_LEVELS,
  grokReasoningEffortChoices,
  hostToolsAgentModeEnabled,
  importantEnvKeysByAgent,
  importantFieldsFor,
  inferGrokMode,
  isOpenCodeV1Release,
  latestReleaseOffer,
  materializeClaudeHardeningFlags,
  patchCodexConfigTomlText,
  patchEnvByImportantKey,
  patchImportantConfigText,
  providerToRebindTo,
  codexSandboxSeedsAcpPreset,
  rebaseDeepSeekDraft,
  setClaudeEnvFlagInConfigText,
  setClaudeThinkingSummaries,
  setHostToolsAgentMode,
  showsCodexReadOnlyAcpWarning,
  toggleGrokReasoningEffort,
} from "./acp-agent-settings"
import { parse as parseTomlDocument } from "smol-toml"
import type {
  AcpAgentInfo,
  AdapterInfo,
  AgentType,
  ModelProviderInfo,
  PreflightResult,
} from "@/lib/types"

function makeAgent(overrides: Partial<AcpAgentInfo>): AcpAgentInfo {
  return {
    agent_type: "hermes" as AgentType,
    skills_capable: true,
    registry_id: "hermes",
    registry_version: "0.16.0",
    supports_custom_version: false,
    name: "Hermes Agent",
    description: "",
    available: true,
    distribution_type: "uvx",
    is_acp_adapter: false,
    custom_source: null,
    enabled: true,
    sort_order: 0,
    installed_version: null,
    host_tools_agent_mode: false,
    env: {},
    config_json: null,
    config_file_path: null,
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
    ...overrides,
  }
}

// `disabled` lives only on the frontend-synthesized fix variant, not on the
// backend FixAction member of the union — narrow before reading it.
function fixDisabled(fix: unknown): boolean {
  return (
    typeof fix === "object" &&
    fix !== null &&
    "disabled" in fix &&
    (fix as Record<string, unknown>).disabled === true
  )
}

// A full Grok draft, custom-model + compaction fields defaulted empty. Typed
// from the function's own parameter so it stays in sync with the panel shape.
// Defaults to the `custom` auth method so the custom-model save cases below
// exercise the [model.<id>] path; non-custom gating is covered separately.
type GrokDraftInput = Parameters<typeof buildGrokStructuredConfig>[0]
const grokDraft = (
  overrides: Partial<GrokDraftInput> = {}
): GrokDraftInput => ({
  grokAuthMode: "custom",
  grokPermissionMode: "",
  grokReasoningEffort: "",
  grokCustomModelId: "",
  grokCustomBaseUrl: "",
  grokCustomApiKey: "",
  grokCustomApiBackend: "responses",
  grokCustomContextWindow: "",
  grokCustomReasoningEfforts: [],
  grokCustomReasoningEffortsBaseline: [],
  grokAutoCompactThreshold: "",
  ...overrides,
})
// The custom-model group when no model id is set (all removed / null).
const emptyCustoms = {
  customModelId: null,
  customBaseUrl: null,
  customApiKey: null,
  customApiBackend: null,
  customContextWindow: null,
  customReasoningEfforts: null,
  autoCompactThresholdPercent: null,
}

type CodexSandboxDraft = Parameters<typeof buildCodexSandboxConfig>[0]

const CODEX_GRANULAR_SEED = {
  sandbox_approval: true,
  rules: true,
  skill_approval: false,
  request_permissions: false,
  mcp_elicitations: true,
}

/** A draft whose baseline equals its current values — i.e. "nothing touched
 * yet", exactly what `buildAgentDraft` produces from a freshly-read config. */
function codexSandboxDraft(
  disk: Partial<CodexSandboxDraft> = {},
  edits: Partial<CodexSandboxDraft> = {}
): CodexSandboxDraft {
  const seeded = {
    codexApprovalPolicy: "" as CodexSandboxDraft["codexApprovalPolicy"],
    codexGranular: CODEX_GRANULAR_SEED,
    codexSandboxMode: "" as CodexSandboxDraft["codexSandboxMode"],
    codexWritableRootsText: "",
    codexNetworkAccess: false,
    codexExcludeTmpdirEnvVar: false,
    codexExcludeSlashTmp: false,
    ...disk,
  }
  return {
    ...seeded,
    ...edits,
    codexSandboxBaseline: codexSandboxBaselineOf(seeded),
  }
}

// Providers arrive ordered by row id, so falling straight to the head of the
// list rebound the agent to its OLDEST provider whenever the auth-mode dropdown
// round-tripped through another mode, and the rebind copies that provider's
// model names over the one the user was on. The rendered round trip is pinned
// in acp-agent-settings.provider-rebind.test.tsx.
describe("bindingModelOf — the agent's own model value for its provider", () => {
  const draft = {
    model: "",
    claudeMainModel: "",
    claudeReasoningModel: "",
    claudeDefaultHaikuModel: "",
    claudeDefaultSonnetModel: "",
    claudeDefaultOpusModel: "",
    claudeDefaultFableModel: "",
    claudeCustomModelOption: "",
    claudeCustomModelOptionName: "",
    claudeCustomModelOptionDescription: "",
    providerPickerModels: [] as string[],
    codexModelList: { customs: [] } as Parameters<
      typeof bindingModelOf
    >[1]["codexModelList"],
    envText: "",
    antigravityBindingModel: null as string | null,
  }

  it("carries a Claude binding's slots and picker rows", () => {
    expect(
      JSON.parse(
        bindingModelOf("claude_code", {
          ...draft,
          claudeMainModel: " glm-5.2 ",
          providerPickerModels: ["kimi-k3"],
        }) ?? "{}"
      )
    ).toEqual({ main: "glm-5.2", pickerModels: ["kimi-k3"] })
  })

  // Codex's own catalog with a built-in picked as the default serializes to
  // nothing; the binding still has to carry the default, or the save clears
  // codex's root `model`.
  it("keeps a Codex default that names a built-in model", () => {
    expect(
      bindingModelOf("codex", {
        ...draft,
        codexModelList: { customs: [], default: "gpt-5.5" },
      })
    ).toBe(JSON.stringify({ customs: [], default: "gpt-5.5" }))
    expect(bindingModelOf("codex", draft)).toBeNull()
  })

  // The raw env editor changes a single model without the structured field
  // knowing; what the save sends is what the binding must say.
  it("takes a single model from the env the save sends", () => {
    expect(
      bindingModelOf("deepseek", {
        ...draft,
        model: "stale",
        envText: "DEEPSEEK_ACP_MODEL=deepseek-v4",
      })
    ).toBe("deepseek-v4")
    expect(bindingModelOf("deepseek", { ...draft, model: "stale" })).toBeNull()
    // Antigravity's: the stored levels, with the raw editor's default model —
    // a deleted AGY_ACP_DEFAULT_MODEL line is cleared, not restored from the
    // draft's stale model.
    const levels =
      '{"default":"old","models":[{"id":"m","levels":["high"],"defaultLevel":"high"}]}'
    expect(
      bindingModelOf("antigravity", {
        ...draft,
        model: "stale",
        envText: "AGY_ACP_DEFAULT_MODEL=gemini-3.8-flash",
        antigravityBindingModel: levels,
      })
    ).toBe(
      '{"default":"gemini-3.8-flash","models":[{"id":"m","levels":["high"],"defaultLevel":"high"}]}'
    )
    expect(
      bindingModelOf("antigravity", {
        ...draft,
        model: "stale",
        antigravityBindingModel: levels,
      })
    ).toBe('{"models":[{"id":"m","levels":["high"],"defaultLevel":"high"}]}')
    expect(
      bindingModelOf("antigravity", { ...draft, model: "stale" })
    ).toBeNull()
    expect(bindingModelOf("gemini", { ...draft, model: "gemini-3-pro" })).toBe(
      "gemini-3-pro"
    )
    expect(
      bindingModelOf("gemini", {
        ...draft,
        model: "gemini-3-pro",
        envText: "GEMINI_MODEL=gemini-3-flash",
      })
    ).toBe("gemini-3-flash")
    // A generic alias is not the binding's model.
    expect(
      bindingModelOf("gemini", { ...draft, envText: "MODEL=legacy-model" })
    ).toBeNull()
  })
})

describe("providerToRebindTo", () => {
  function provider(id: number): ModelProviderInfo {
    return {
      id,
      name: `provider-${id}`,
      api_key: "",
      api_key_masked: "",
      endpoints: [],
      models: [],
      preset_id: null,
      bound_agents: [],
      created_at: "",
      updated_at: "",
    }
  }
  const available = [provider(1), provider(2), provider(3)]

  it("returns to the user's last pick, not the head", () => {
    expect(providerToRebindTo(available, 2, null)?.id).toBe(2)
  })

  it("prefers the last pick over the binding saved on the agent", () => {
    expect(providerToRebindTo(available, 3, 2)?.id).toBe(3)
  })

  it("returns to the saved binding when nothing was picked in the panel", () => {
    expect(providerToRebindTo(available, undefined, 2)?.id).toBe(2)
  })

  it("skips a last pick that is gone and returns to the saved binding", () => {
    expect(providerToRebindTo(available, 9, 2)?.id).toBe(2)
  })

  it("falls back to the head for a first-time pick", () => {
    expect(providerToRebindTo(available, undefined, null)?.id).toBe(1)
  })

  it("falls back to the head when every candidate is gone", () => {
    expect(providerToRebindTo([provider(3), provider(4)], 2, 1)?.id).toBe(3)
  })

  it("has nothing to bind to when no provider exists", () => {
    expect(providerToRebindTo([], 2, 2)).toBeNull()
  })
})

describe("buildCodexSandboxConfig — Codex sandbox/approval save patch", () => {
  // The core contract. The panel also sends the raw config.toml text and the
  // backend applies this patch last, so a field the user did not move must not
  // appear at all — otherwise a hand-edit in the raw editor gets reverted by
  // the panel's stale value for that key.
  it("sends nothing when no control moved", () => {
    expect(
      buildCodexSandboxConfig(
        codexSandboxDraft({
          codexApprovalPolicy: "never",
          codexSandboxMode: "workspace-write",
          codexWritableRootsText: "/srv/one",
          codexNetworkAccess: true,
        })
      )
    ).toEqual({})
  })

  it("sends only the field that moved", () => {
    expect(
      buildCodexSandboxConfig(
        codexSandboxDraft(
          { codexApprovalPolicy: "never", codexSandboxMode: "read-only" },
          { codexSandboxMode: "danger-full-access" }
        )
      )
    ).toEqual({ sandboxMode: "danger-full-access" })
  })

  // Clearing a control back to "not set" must reach the backend as an explicit
  // null (remove the key), not as an absent field (leave it alone).
  it("clears a control with an explicit null", () => {
    expect(
      buildCodexSandboxConfig(
        codexSandboxDraft(
          { codexSandboxMode: "never" as never },
          {
            codexSandboxMode: "",
          }
        )
      )
    ).toEqual({ sandboxMode: null })
  })

  // Approval is one externally tagged key upstream, so both representations
  // travel together whenever either side changes.
  it("moves the approval preset and granular table as a pair", () => {
    const toGranular = buildCodexSandboxConfig(
      codexSandboxDraft(
        { codexApprovalPolicy: "never" },
        { codexApprovalPolicy: "granular" }
      )
    )
    expect(toGranular).toEqual({
      approvalPolicy: null,
      granular: CODEX_GRANULAR_SEED,
    })

    const toPreset = buildCodexSandboxConfig(
      codexSandboxDraft(
        { codexApprovalPolicy: "granular" },
        { codexApprovalPolicy: "on-request" }
      )
    )
    expect(toPreset).toEqual({ approvalPolicy: "on-request", granular: null })
  })

  it("detects a flipped granular switch while staying on granular", () => {
    const patch = buildCodexSandboxConfig(
      codexSandboxDraft(
        { codexApprovalPolicy: "granular" },
        {
          codexApprovalPolicy: "granular",
          codexGranular: { ...CODEX_GRANULAR_SEED, rules: false },
        }
      )
    )
    expect(patch.granular).toEqual({ ...CODEX_GRANULAR_SEED, rules: false })
    expect(patch.approvalPolicy).toBeNull()
  })

  // codex only reads the workspace-write group under `workspace-write`, so
  // dormant values are inert — clearing them would destroy the user's roots on
  // a round-trip through read-only or full-access.
  it("does not touch dormant workspace-write values when the mode changes", () => {
    expect(
      buildCodexSandboxConfig(
        codexSandboxDraft(
          {
            codexSandboxMode: "workspace-write",
            codexWritableRootsText: "/srv/one",
            codexNetworkAccess: true,
          },
          { codexSandboxMode: "danger-full-access" }
        )
      )
    ).toEqual({ sandboxMode: "danger-full-access" })
  })

  it("sends a flag toggle without disturbing its siblings", () => {
    expect(
      buildCodexSandboxConfig(
        codexSandboxDraft(
          { codexWritableRootsText: "/srv/one", codexNetworkAccess: true },
          { codexExcludeSlashTmp: true }
        )
      )
    ).toEqual({ excludeSlashTmp: true })
  })

  it("normalizes the roots box and ignores cosmetic whitespace", () => {
    expect(
      buildCodexSandboxConfig(
        codexSandboxDraft(
          { codexWritableRootsText: "/srv/one" },
          { codexWritableRootsText: "  /srv/one  \n\n" }
        )
      )
    ).toEqual({})
    expect(
      buildCodexSandboxConfig(
        codexSandboxDraft(
          {},
          { codexWritableRootsText: " /srv/one \n\n/srv/two\n" }
        )
      )
    ).toEqual({ writableRoots: ["/srv/one", "/srv/two"] })
  })

  // codex does NOT reject a relative writable_roots entry — it resolves it
  // against CODEX_HOME, so "docs" would silently grant write access to
  // ~/.codex/docs. The save must fail loudly instead.
  it("refuses relative writable roots the user just typed", () => {
    expect(() =>
      buildCodexSandboxConfig(
        codexSandboxDraft({}, { codexWritableRootsText: "/srv/ok\ndocs/rel" })
      )
    ).toThrow(/docs\/rel/)
  })

  // A relative root already on disk is not this save's problem: the field is
  // untouched, so it is not in the patch and must not block the save.
  it("tolerates a pre-existing relative root while it stays untouched", () => {
    expect(
      buildCodexSandboxConfig(
        codexSandboxDraft(
          { codexWritableRootsText: "rel/dir" },
          { codexNetworkAccess: true }
        )
      )
    ).toEqual({ networkAccess: true })
  })

  it("accepts POSIX and Windows absolute roots", () => {
    expect(
      buildCodexSandboxConfig(
        codexSandboxDraft(
          {},
          {
            codexWritableRootsText:
              "/srv/one\nC:\\work\\repo\n\\\\server\\share",
          }
        )
      ).writableRoots
    ).toHaveLength(3)
  })
})

describe("codexSandboxSaveConfig — omit the field when nothing moved", () => {
  it("returns undefined for an untouched group", () => {
    expect(
      codexSandboxSaveConfig(
        codexSandboxDraft({ codexApprovalPolicy: "never" })
      )
    ).toBeUndefined()
  })

  it("returns the patch once a control moves", () => {
    expect(
      codexSandboxSaveConfig(
        codexSandboxDraft({}, { codexSandboxMode: "read-only" })
      )
    ).toEqual({ sandboxMode: "read-only" })
  })
})

describe("buildGrokStructuredConfig — Grok panel save payload", () => {
  // A chosen dropdown value passes through. These become [ui].permission_mode /
  // [models].default_reasoning_effort on save.
  it("passes chosen values through", () => {
    expect(
      buildGrokStructuredConfig(
        grokDraft({
          grokPermissionMode: "bypassPermissions",
          grokReasoningEffort: "high",
        })
      )
    ).toEqual({
      permissionMode: "bypassPermissions",
      defaultReasoningEffort: "high",
      ...emptyCustoms,
    })
  })

  // The empty "unset / use default" choice maps to null, which the backend
  // treats as "remove this key" — so unsetting a control clears it from
  // config.toml rather than writing an empty string.
  it("maps unset (empty) fields to null", () => {
    expect(buildGrokStructuredConfig(grokDraft())).toEqual({
      permissionMode: null,
      defaultReasoningEffort: null,
      ...emptyCustoms,
    })
  })

  // A custom model id activates the whole [model.<id>] group; api_backend
  // defaults to `responses`, numerics parse, and compaction is independent.
  it("writes the custom model group when a model id is set", () => {
    expect(
      buildGrokStructuredConfig(
        grokDraft({
          grokCustomModelId: "  my-grok  ",
          grokCustomBaseUrl: "https://gw/v1",
          grokCustomApiKey: "xai-123",
          grokCustomApiBackend: "chat_completions",
          grokCustomContextWindow: "131072",
          grokAutoCompactThreshold: "80",
        })
      )
    ).toEqual({
      permissionMode: null,
      defaultReasoningEffort: null,
      customModelId: "my-grok",
      customBaseUrl: "https://gw/v1",
      customApiKey: "xai-123",
      customApiBackend: "chat_completions",
      customContextWindow: 131072,
      customReasoningEfforts: null,
      autoCompactThresholdPercent: 80,
    })
  })

  // Model-scoped fields are dropped without a model id, but the session-global
  // compaction threshold still parses.
  it("drops model-scoped fields when the model id is empty", () => {
    expect(
      buildGrokStructuredConfig(
        grokDraft({
          grokCustomBaseUrl: "https://gw/v1",
          grokCustomApiKey: "xai-123",
          grokAutoCompactThreshold: "70",
        })
      )
    ).toEqual({
      permissionMode: null,
      defaultReasoningEffort: null,
      ...emptyCustoms,
      autoCompactThresholdPercent: 70,
    })
  })

  // Blank backend with a model set defaults to `responses`; the threshold clamps
  // to 0–100 and a non-positive context window is omitted.
  it("defaults the backend and clamps numeric ranges", () => {
    expect(
      buildGrokStructuredConfig(
        grokDraft({
          grokCustomModelId: "foo",
          grokCustomApiBackend: "",
          grokCustomContextWindow: "0",
          grokAutoCompactThreshold: "150",
        })
      )
    ).toEqual({
      permissionMode: null,
      defaultReasoningEffort: null,
      customModelId: "foo",
      customBaseUrl: null,
      customApiKey: null,
      customApiBackend: "responses",
      customContextWindow: null,
      customReasoningEfforts: null,
      autoCompactThresholdPercent: 100,
    })
  })

  // The custom-model group is written ONLY in the `custom` auth method. In
  // subscription / api_key mode the [model.<id>] block is dropped even if the
  // (now-hidden) custom fields still hold values — so switching away removes it,
  // while method-independent fields (reasoning effort) still pass through.
  it("drops the custom model when the auth method isn't custom", () => {
    const filled = {
      grokCustomModelId: "my-grok",
      grokCustomBaseUrl: "https://gw/v1",
      grokCustomApiKey: "xai-123",
      grokCustomApiBackend: "chat_completions",
      grokCustomContextWindow: "131072",
    }
    for (const mode of ["subscription", "api_key"] as const) {
      expect(
        buildGrokStructuredConfig(
          grokDraft({
            ...filled,
            grokAuthMode: mode,
            grokReasoningEffort: "high",
          })
        )
      ).toEqual({
        permissionMode: null,
        defaultReasoningEffort: "high",
        ...emptyCustoms,
      })
    }
  })
})

describe("Grok custom model reasoning-effort levels", () => {
  // Levels ride with an active model only once the chips moved off the list
  // they were read as — an emptied list too, which removes the key. Untouched
  // chips, or no active model, send null ("leave it as it is").
  it("sends the levels only once the chips moved", () => {
    const levels = ["low", "medium", "high", "xhigh"]
    const custom = { grokCustomModelId: "grok-4.7" }
    expect(
      buildGrokStructuredConfig(
        grokDraft({ ...custom, grokCustomReasoningEfforts: levels })
      ).customReasoningEfforts
    ).toEqual(levels)
    expect(
      buildGrokStructuredConfig(
        grokDraft({
          ...custom,
          grokCustomReasoningEfforts: [],
          grokCustomReasoningEffortsBaseline: ["high"],
        })
      ).customReasoningEfforts
    ).toEqual([])
    // Untouched, or toggled back to what was read: nothing to send.
    for (const read of [[], ["xhigh", "high"]]) {
      expect(
        buildGrokStructuredConfig(
          grokDraft({
            ...custom,
            grokCustomReasoningEfforts: [...read],
            grokCustomReasoningEffortsBaseline: read,
          })
        ).customReasoningEfforts
      ).toBeNull()
    }
    // Reordering is a move: the first level is where Grok starts a session.
    expect(
      buildGrokStructuredConfig(
        grokDraft({
          ...custom,
          grokCustomReasoningEfforts: ["high", "xhigh"],
          grokCustomReasoningEffortsBaseline: ["xhigh", "high"],
        })
      ).customReasoningEfforts
    ).toEqual(["high", "xhigh"])
    // No active custom model: null like the rest of the group.
    expect(
      buildGrokStructuredConfig(
        grokDraft({ grokCustomReasoningEfforts: levels })
      ).customReasoningEfforts
    ).toBeNull()
    expect(
      buildGrokStructuredConfig(
        grokDraft({
          ...custom,
          grokAuthMode: "api_key",
          grokCustomReasoningEfforts: levels,
        })
      ).customReasoningEfforts
    ).toBeNull()
  })

  // The raw editor's text is the merge base and the structured values land on
  // top: re-sending the levels that were read would revert ones typed there.
  it("keeps levels typed into the raw config.toml editor", () => {
    const onDisk = '[models]\ndefault = "grok-4.7"\n\n[model."grok-4.7"]\n'
    const edited = `${onDisk}reasoning_efforts = ["low", "high"]\n`
    const opts = buildGrokSaveOptions(
      {
        ...grokDraft({ grokCustomModelId: "grok-4.7" }),
        grokConfigTomlText: edited,
      },
      onDisk
    )
    expect(opts.grokConfigTomlText).toBe(edited)
    expect(opts.grokStructured.customModelId).toBe("grok-4.7")
    expect(opts.grokStructured.customReasoningEfforts).toBeNull()
  })

  // Only Grok's canonical levels are offered (an unknown one would make Grok
  // drop the whole list); `none` is left out of the chips.
  it("offers Grok's canonical levels, plus any other level already saved", () => {
    expect(GROK_REASONING_EFFORT_LEVELS).toEqual([
      "minimal",
      "low",
      "medium",
      "high",
      "xhigh",
      "max",
    ])
    expect(grokReasoningEffortChoices([])).toEqual(GROK_REASONING_EFFORT_LEVELS)
    // A hand-written level stays visible (once) so it can be turned off.
    expect(grokReasoningEffortChoices(["none", "high", "none"])).toEqual([
      ...GROK_REASONING_EFFORT_LEVELS,
      "none",
    ])
  })

  it("adds a level in chip order and drops every copy when turned off", () => {
    expect(toggleGrokReasoningEffort([], "high")).toEqual(["high"])
    expect(toggleGrokReasoningEffort(["high"], "low")).toEqual(["low", "high"])
    expect(toggleGrokReasoningEffort(["low", "high"], "xhigh")).toEqual([
      "low",
      "high",
      "xhigh",
    ])
    // Extras stay, after the canonical levels.
    expect(toggleGrokReasoningEffort(["none", "high"], "low")).toEqual([
      "low",
      "high",
      "none",
    ])
    expect(toggleGrokReasoningEffort(["low", "high", "low"], "low")).toEqual([
      "high",
    ])
    expect(toggleGrokReasoningEffort(["none"], "none")).toEqual([])
  })
})

describe("buildGrokSaveOptions — one save persists both surfaces", () => {
  const base = grokDraft({
    grokPermissionMode: "ask",
    grokReasoningEffort: "high",
  })

  // Advanced editor unchanged → send ONLY the structured controls; the backend
  // merges them onto the fresh on-disk config (no stale snapshot to clobber
  // concurrent edits).
  it("omits raw TOML when the advanced editor matches disk", () => {
    const opts = buildGrokSaveOptions(
      { ...base, grokConfigTomlText: "[ui]\n" },
      "[ui]\n"
    )
    expect(opts.grokConfigTomlText).toBeUndefined()
    expect(opts.grokStructured).toEqual({
      permissionMode: "ask",
      defaultReasoningEffort: "high",
      ...emptyCustoms,
    })
  })

  // Advanced editor edited → send it as the merge base so the user's other-key
  // edits are saved TOGETHER with the structured controls in one action (no
  // separate save that could discard either surface).
  it("includes raw TOML when the advanced editor was edited", () => {
    const opts = buildGrokSaveOptions(
      { ...base, grokConfigTomlText: "[ui]\nvim_mode = true\n" },
      "[ui]\n"
    )
    expect(opts.grokConfigTomlText).toBe("[ui]\nvim_mode = true\n")
  })

  // A null on-disk value (no file yet) is treated as empty for the dirty check.
  it("treats null on-disk config as empty", () => {
    expect(
      buildGrokSaveOptions({ ...base, grokConfigTomlText: "" }, null)
        .grokConfigTomlText
    ).toBeUndefined()
    expect(
      buildGrokSaveOptions({ ...base, grokConfigTomlText: "x" }, null)
        .grokConfigTomlText
    ).toBe("x")
  })
})

describe("inferGrokMode — Grok auth-method recognition", () => {
  // An explicit knob always wins, even against a present/absent key.
  it("honors an explicit GROK_AUTH_MODE knob", () => {
    expect(inferGrokMode({ GROK_AUTH_MODE: "subscription" })).toBe(
      "subscription"
    )
    expect(inferGrokMode({ GROK_AUTH_MODE: "api_key", XAI_API_KEY: "" })).toBe(
      "api_key"
    )
    // Subscription wins even if a stale key lingers in env.
    expect(
      inferGrokMode({ GROK_AUTH_MODE: "subscription", XAI_API_KEY: "xai-1" })
    ).toBe("subscription")
  })

  // Legacy rows (no knob): a saved key implies api_key, else subscription.
  it("falls back to XAI_API_KEY presence for legacy rows", () => {
    expect(inferGrokMode({ XAI_API_KEY: "xai-abc" })).toBe("api_key")
    expect(inferGrokMode({ XAI_API_KEY: "   " })).toBe("subscription")
    expect(inferGrokMode({})).toBe("subscription")
  })

  // An unrecognized knob value is ignored, falling through to key presence.
  it("ignores an unknown knob value", () => {
    expect(inferGrokMode({ GROK_AUTH_MODE: "bogus" })).toBe("subscription")
    expect(
      inferGrokMode({ GROK_AUTH_MODE: "bogus", XAI_API_KEY: "xai-1" })
    ).toBe("api_key")
  })

  // The custom-endpoint method: an explicit knob wins; else a configured custom
  // model (in config.toml, surfaced via the hasCustomModel flag) implies it and
  // outranks a lingering key.
  it("recognizes the custom endpoint method", () => {
    expect(inferGrokMode({ GROK_AUTH_MODE: "custom" })).toBe("custom")
    expect(inferGrokMode({}, true)).toBe("custom")
    expect(inferGrokMode({ XAI_API_KEY: "xai-1" }, true)).toBe("custom")
    // An explicit knob still wins over the custom-model flag.
    expect(inferGrokMode({ GROK_AUTH_MODE: "api_key" }, true)).toBe("api_key")
  })
})

describe("buildAcpAdapterCheck", () => {
  function makeAdapter(overrides: Partial<AdapterInfo> = {}): AdapterInfo {
    return {
      adapter_package: "@agentclientprotocol/claude-agent-acp@0.63.0",
      adapter_cmd: "claude-agent-acp",
      adapter_installed: false,
      native_cmd: "claude",
      native_label: "Claude Code CLI",
      native_path: "/opt/homebrew/bin/claude",
      shared_config_dir: "~/.claude",
      docs_url: "https://docs.codeg.app/guide/supported-agents#acp-adapters",
      ...overrides,
    }
  }

  // Nothing for the ten agents whose registry command IS the vendor CLI, and
  // nothing before preflight resolves — the card must never appear speculatively.
  it("produces nothing for non-adapter agents or before preflight resolves", () => {
    expect(buildAcpAdapterCheck(null)).toBeNull()
    expect(buildAcpAdapterCheck(undefined)).toBeNull()
  })

  // The whole point of the card: the user has `claude`, we say so by path, and
  // name the different thing we actually need.
  it("names the detected CLI, the adapter package and the shared config dir", () => {
    const check = buildAcpAdapterCheck(makeAdapter())
    expect(check?.check_id).toBe("acp_adapter")
    // warn, not fail: Version Status below already fails: this one explains.
    expect(check?.status).toBe("warn")
    expect(check?.message).toContain("/opt/homebrew/bin/claude")
    expect(check?.message).toContain(
      "@agentclientprotocol/claude-agent-acp@0.63.0"
    )
    expect(check?.message).toContain("~/.claude")
  })

  // Undetected vendor CLI is not a dead end — the explanation still stands, it
  // just can't point at a path.
  it("still explains the split when no vendor CLI was found", () => {
    const check = buildAcpAdapterCheck(makeAdapter({ native_path: null }))
    expect(check?.status).toBe("warn")
    expect(check?.message).toContain(
      "@agentclientprotocol/claude-agent-acp@0.63.0"
    )
    expect(check?.message).not.toContain("/opt/homebrew/bin/claude")
  })

  // Installed → pass, so renderCheck collapses it and a working setup isn't
  // nagged by an explainer it no longer needs.
  it("passes once the adapter is installed", () => {
    const check = buildAcpAdapterCheck(makeAdapter({ adapter_installed: true }))
    expect(check?.status).toBe("pass")
    expect(check?.message).toContain("claude-agent-acp")
  })

  // Exactly one action, and it never duplicates the Install button that lives
  // on the Version Status card directly below.
  it("offers only a docs link, never a second install button", () => {
    const check = buildAcpAdapterCheck(makeAdapter())
    expect(check?.fixes).toHaveLength(1)
    expect(check?.fixes[0].kind).toBe("open_url")
    expect(check?.fixes[0].payload).toContain("#acp-adapters")
  })
})

describe("getAgentChecks adapter ordering", () => {
  // The explainer answers "why does this say not installed?" and must be read
  // BEFORE the Version Status card that offers the fix.
  it("puts the adapter card first, then version, then backend checks", () => {
    const checks = getAgentChecks(
      makeAgent({
        agent_type: "claude_code" as AgentType,
        distribution_type: "npx",
        is_acp_adapter: true,
        registry_version: "0.63.0",
        installed_version: null,
      }),
      {
        result: {
          agent_type: "claude_code" as AgentType,
          agent_name: "Claude Code",
          passed: true,
          checks: [
            {
              check_id: "node_available",
              label: "Node.js",
              status: "pass",
              message: "Node.js v22.0.0 available",
              fixes: [],
            },
          ],
          adapter: {
            adapter_package: "@agentclientprotocol/claude-agent-acp@0.63.0",
            adapter_cmd: "claude-agent-acp",
            adapter_installed: false,
            native_cmd: "claude",
            native_label: "Claude Code CLI",
            native_path: "/usr/local/bin/claude",
            shared_config_dir: "~/.claude",
            docs_url:
              "https://docs.codeg.app/guide/supported-agents#acp-adapters",
          },
        },
      }
    )

    expect(checks.map((c) => c.check_id)).toEqual([
      "acp_adapter",
      "version_status",
      "node_available",
    ])
  })

  // A plain agent's list is byte-for-byte what it was before this feature.
  it("adds nothing for an agent with no adapter relation", () => {
    const checks = getAgentChecks(
      makeAgent({ distribution_type: "npx", installed_version: "1.0.0" }),
      {
        result: {
          agent_type: "gemini" as AgentType,
          agent_name: "Gemini CLI",
          passed: true,
          checks: [],
          adapter: null,
        },
      }
    )
    expect(checks.some((c) => c.check_id === "acp_adapter")).toBe(false)
  })
})

describe("buildVersionCheck", () => {
  // A manually written definition has no registry behind it — its stored
  // version is user-typed — so the check must show the local side alone and
  // never manufacture an "upgrade available" against that noise.
  it("shows only the local version for a manually added custom agent", () => {
    const installed = buildVersionCheck(
      makeAgent({
        agent_type: "custom:goose" as AgentType,
        distribution_type: "npx",
        custom_source: "manual",
        registry_version: "0.0.0",
        installed_version: "1.44.0",
      })
    )
    expect(installed?.status).toBe("pass")
    // The manual pass message, not the generic "Already latest" (there is no
    // "latest" to be at). The mocked translator returns raw templates, so
    // assertions stay at the template level.
    expect(installed?.message).toContain("Installed")
    expect(installed?.message).not.toContain("Already latest")
    // The registry-comparison flow would have produced an upgrade hint here
    // (0.0.0 < 1.44.0 is "not latest" in the generic flow's terms).
    expect(installed?.fixes.some((fix) => fix.kind === "upgrade_npx")).toBe(
      false
    )
    expect(installed?.fixes.some((fix) => fix.kind === "uninstall_npx")).toBe(
      true
    )
  })

  it("still demands an install for a manual custom agent with no local version", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "custom:goose" as AgentType,
        distribution_type: "npx",
        custom_source: "manual",
        registry_version: "0.0.0",
        installed_version: null,
      })
    )
    expect(check?.status).toBe("fail")
    expect(check?.fixes.some((fix) => fix.kind === "install_npx")).toBe(true)
  })

  // A registry-added custom agent keeps the full recommended/local comparison —
  // its stored version is a real registry snapshot.
  it("keeps the recommended comparison for a registry-added custom agent", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "custom:goose" as AgentType,
        distribution_type: "npx",
        custom_source: "registry",
        registry_version: "2.0.0",
        installed_version: "1.0.0",
      })
    )
    expect(check?.status).toBe("warn")
    expect(check?.message).toContain("Upgrade available")
    expect(check?.fixes.some((fix) => fix.kind === "upgrade_npx")).toBe(true)
  })

  // Antigravity's CLI ships as one self-contained executable per release
  // target, so codeg installs it the way it installs OpenCode: the same
  // Version Status card, with Install / Upgrade / Uninstall, Custom install and
  // the unreviewed-latest offer. No Antigravity-specific copy is involved, and
  // none should become necessary — this test is the guard that the managed
  // install reaches the settings page at all.
  const antigravity = (installed: string | null) =>
    makeAgent({
      agent_type: "antigravity" as AgentType,
      registry_id: "antigravity-acp",
      name: "Google Antigravity",
      distribution_type: "binary",
      registry_version: "1.5.20",
      supports_custom_version: true,
      installed_version: installed,
    })

  it("offers Antigravity the managed install flow", () => {
    const missing = buildVersionCheck(antigravity(null))
    expect(missing?.status).toBe("fail")
    expect(missing?.message).toContain("Click Install")
    expect(missing?.fixes.map((fix) => fix.kind)).toEqual(["download_binary"])
    // Custom install rides along, because the pinned URL carries the version.
    expect(missing?.footerFixes?.map((fix) => fix.kind)).toEqual([
      "custom_install",
    ])

    const current = buildVersionCheck(antigravity("1.5.20"))
    expect(current?.status).toBe("pass")
    expect(current?.message).toContain("Already latest")
    expect(current?.fixes.map((fix) => fix.kind)).toEqual(["uninstall_binary"])

    const behind = buildVersionCheck(antigravity("1.5.19"))
    expect(behind?.status).toBe("warn")
    expect(behind?.message).toContain("Upgrade available")
    expect(behind?.fixes.some((fix) => fix.kind === "upgrade_binary")).toBe(
      true
    )
  })

  // codeg refuses OpenCode 1.x at launch, so an installed 1.x is a failure
  // that names the upgrade, not an optional "upgrade available".
  it("fails an installed OpenCode 1.x and offers the upgrade", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "open_code" as AgentType,
        registry_id: "opencode",
        distribution_type: "binary",
        registry_version: "2.2.0",
        installed_version: "1.19.3",
      })
    )
    expect(check?.status).toBe("fail")
    expect(check?.message).toContain("OpenCode 1.x is unsupported")
    expect(check?.fixes.map((fix) => fix.kind)).toEqual([
      "upgrade_binary",
      "uninstall_binary",
    ])
  })

  it("keeps the usual comparison for OpenCode 2 and preview builds", () => {
    const behind = buildVersionCheck(
      makeAgent({
        agent_type: "open_code" as AgentType,
        registry_id: "opencode",
        distribution_type: "binary",
        registry_version: "2.2.0",
        installed_version: "2.1.4",
      })
    )
    expect(behind?.status).toBe("warn")
    expect(behind?.message).toContain("Upgrade available")

    const current = buildVersionCheck(
      makeAgent({
        agent_type: "open_code" as AgentType,
        registry_id: "opencode",
        distribution_type: "binary",
        registry_version: "2.2.0",
        installed_version: "2.2.0",
      })
    )
    expect(current?.status).toBe("pass")
  })

  it("judges only OpenCode releases as 1.x", () => {
    expect(isOpenCodeV1Release("1.19.3")).toBe(true)
    expect(isOpenCodeV1Release(" 1.18.33 ")).toBe(true)
    expect(isOpenCodeV1Release("0.15.31")).toBe(true)
    expect(isOpenCodeV1Release("1.19.5-beta.1")).toBe(true)
    expect(isOpenCodeV1Release("2.0.0")).toBe(false)
    expect(isOpenCodeV1Release("2.2.0")).toBe(false)
    // Preview channels publish as 0.0.0-<tag> whatever the build's age.
    expect(isOpenCodeV1Release("0.0.0-dev-202609282300")).toBe(false)
    expect(isOpenCodeV1Release("1.19")).toBe(false)
    expect(isOpenCodeV1Release("local")).toBe(false)
  })

  // uv runtime not ready: a uvx agent (Hermes) must surface a blocked
  // version-status with the agent-install action DISABLED — the actual install
  // happens via the separate "Install uv" preflight action, not here.
  it("blocks the agent-install action for a uvx agent when uv isn't ready", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "hermes" as AgentType,
        distribution_type: "uvx",
        available: false,
      }),
      false // uvReady
    )

    expect(check?.status).toBe("warn")
    expect(check?.fixes).toHaveLength(1)
    expect(check?.fixes[0].kind).toBe("install_npx")
    expect(fixDisabled(check!.fixes[0])).toBe(true)
  })

  // A prepared package must stay removable even when uv is missing — uninstall
  // only clears the prepared marker and needs no uv.
  it("keeps Uninstall available for a prepared uvx agent when uv isn't ready", () => {
    const check = buildVersionCheck(
      makeAgent({
        distribution_type: "uvx",
        available: false,
        installed_version: "0.16.0",
      }),
      false // uvReady
    )

    expect(check?.status).toBe("warn")
    const installFix = check?.fixes.find((fix) => fix.kind === "install_npx")
    const uninstallFix = check?.fixes.find(
      (fix) => fix.kind === "uninstall_npx"
    )
    expect(installFix).toBeDefined()
    expect(fixDisabled(installFix!)).toBe(true)
    expect(uninstallFix).toBeDefined()
    expect(fixDisabled(uninstallFix!)).toBe(false)
  })

  // uv ready, package not yet prepared: the agent-install action is offered and
  // enabled (this is the prewarm step).
  it("offers an enabled install action for an uv-ready, not-installed uvx agent", () => {
    const check = buildVersionCheck(
      makeAgent({
        distribution_type: "uvx",
        available: true,
        installed_version: null,
      }),
      true // uvReady
    )

    expect(check?.status).toBe("fail")
    const installFix = check?.fixes.find((fix) => fix.kind === "install_npx")
    expect(installFix).toBeDefined()
    expect(fixDisabled(installFix!)).toBe(false)
  })

  // A uvx agent is never platform-unsupported (uvx runs everywhere) — even when
  // unavailable + uv treated ready (no preflight result), it must NOT produce
  // the dead-end platform-unsupported message.
  it("never shows platform-unsupported for a uvx agent", () => {
    const check = buildVersionCheck(
      makeAgent({ distribution_type: "uvx", available: false }),
      true // uvReady (optimistic, e.g. preflight not loaded)
    )

    expect(check?.fixes.length).toBeGreaterThan(0)
    expect(check?.message).not.toContain("does not support")
  })

  // An unavailable binary agent genuinely has no binary for this platform, so
  // the dead-end platform-unsupported state (no fixes) is correct there.
  it("keeps the no-fix platform-unsupported state for an unavailable binary agent", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "codex" as AgentType,
        distribution_type: "binary",
        available: false,
      })
    )

    expect(check?.status).toBe("fail")
    expect(check?.fixes).toHaveLength(0)
  })

  // An installed agent at the pin is the pass state: nothing to upgrade to.
  it("reads Already latest with no Upgrade for an agent at the pin", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "gemini" as AgentType,
        distribution_type: "npx",
        registry_version: "0.57.0",
        installed_version: "0.57.0",
      })
    )
    expect(check?.status).toBe("pass")
    expect(check?.message).toContain("Already latest")
    expect(check?.fixes.some((fix) => fix.kind === "upgrade_npx")).toBe(false)
  })

  // Cursor publishes several builds a day under one date. A pin that moves to
  // a later build of the same day must still reach installs of the earlier
  // one: connect launches whatever build is cached and never downloads, so
  // Upgrade here is the only way the pinned build arrives.
  const cursor = (installed: string) =>
    makeAgent({
      agent_type: "cursor" as AgentType,
      distribution_type: "binary",
      registry_version: "2026.10.14-941492e",
      installed_version: installed,
    })

  it("offers the pinned build to an install of another build of that day", () => {
    const check = buildVersionCheck(cursor("2026.10.14-0f9edde"))
    expect(check?.status).toBe("warn")
    expect(check?.message).toContain("Upgrade available")
    expect(check?.fixes.some((fix) => fix.kind === "upgrade_binary")).toBe(true)
  })

  it("reads Already latest for the pinned build itself", () => {
    for (const installed of [
      "2026.10.14-941492e",
      // The raw first line of a system install's `--version`.
      "cursor-agent 2026.10.14-941492e",
    ]) {
      const check = buildVersionCheck(cursor(installed))
      expect(check?.status).toBe("pass")
      expect(check?.message).toContain("Already latest")
    }
  })

  it("keeps ordering builds of different days by date", () => {
    const behind = buildVersionCheck(cursor("2026.10.01-14929f9"))
    expect(behind?.message).toContain("Upgrade available")
    const ahead = buildVersionCheck(cursor("2026.10.15-1234567"))
    expect(ahead?.status).toBe("pass")
    expect(ahead?.message).toContain("Already latest")
  })

  // Only a suffix on both sides names two builds: a probe that reports build
  // metadata the pin does not carry is not evidence of a different build.
  it("does not read a suffix on one side alone as another build", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "gemini" as AgentType,
        distribution_type: "npx",
        registry_version: "0.57.0",
        installed_version: "0.57.0+e5f1a2c",
      })
    )
    expect(check?.status).toBe("pass")
    expect(check?.message).toContain("Already latest")
  })
})

describe("compareReleaseVersion", () => {
  // The same cases as `is_strictly_newer` in acp/latest_release.rs: the
  // backend decides which version to offer, and this decides whether the
  // installed version already reaches it, so the two must agree.
  const newer = (a: string, b: string) => compareReleaseVersion(a, b) > 0

  it("orders semver by precedence", () => {
    expect(newer("1.0.44", "1.0.41")).toBe(true)
    expect(newer("0.61.0", "0.60.0")).toBe(true)
    expect(newer("2.0.0", "1.99.99")).toBe(true)
    expect(compareReleaseVersion("1.0.41", "1.0.41")).toBe(0)
    expect(newer("1.0.40", "1.0.41")).toBe(false)
    // Prereleases sort below their release, above the one before.
    expect(newer("0.85.0-rc.1", "0.85.0")).toBe(false)
    expect(newer("0.85.0", "0.85.0-rc.1")).toBe(true)
    expect(newer("0.85.0-rc.1", "0.84.0")).toBe(true)
    expect(newer("0.85.0-rc.2", "0.85.0-rc.1")).toBe(true)
    expect(newer("1.0.0-rc.10", "1.0.0-rc.9")).toBe(true)
    expect(newer("1.0.0-beta", "1.0.0-alpha.1")).toBe(true)
    expect(newer("1.0.0-alpha.1", "1.0.0-alpha")).toBe(true)
    // Build metadata carries no precedence.
    expect(compareReleaseVersion("1.0.0+build.2", "1.0.0+build.1")).toBe(0)
    // A leading `v` on either side.
    expect(newer("v1.19.0", "1.18.33")).toBe(true)
    expect(compareReleaseVersion("1.18.33", "v1.18.33")).toBe(0)
  })

  it("orders calendar versions by their numbers, ignoring suffixes", () => {
    // Leading zeros are not semver, so these take the numeric path.
    expect(newer("2026.10.03-abcdef1", "2026.09.26-dd393fe")).toBe(true)
    expect(newer("2026.09.26-dd393fe", "2026.10.03-abcdef1")).toBe(false)
    // Same numbers, different hash: a tie, not newer.
    expect(
      compareReleaseVersion("2026.09.26-aaaaaaa", "2026.09.26-dd393fe")
    ).toBe(0)
    expect(newer("2026.9.7", "2026.9.6")).toBe(true)
    expect(newer("1.2.1.1", "1.2.1")).toBe(true)
    expect(compareReleaseVersion("1.2.1", "1.2.1.0")).toBe(0)
  })
})

describe("unreviewed latest release in Version Status", () => {
  const release = { version: "0.61.0" }
  const gemini = (overrides: Partial<AcpAgentInfo> = {}) =>
    makeAgent({
      agent_type: "gemini" as AgentType,
      distribution_type: "npx",
      registry_version: "0.60.0",
      supports_custom_version: true,
      installed_version: "0.60.0",
      ...overrides,
    })
  const footerKinds = (agent: AcpAgentInfo) =>
    buildVersionCheck(agent, true, release)?.footerFixes?.map((fix) => fix.kind)

  it("is only looked up where Custom install could follow", () => {
    expect(canCheckLatestRelease(gemini())).toBe(true)
    expect(
      canCheckLatestRelease(
        gemini({
          agent_type: "open_code" as AgentType,
          distribution_type: "binary",
        })
      )
    ).toBe(true)
    // Custom install cannot fetch another version of these.
    expect(canCheckLatestRelease(gemini({ distribution_type: "uvx" }))).toBe(
      false
    )
    expect(
      canCheckLatestRelease(gemini({ supports_custom_version: false }))
    ).toBe(false)
    expect(canCheckLatestRelease(gemini({ available: false }))).toBe(false)
    // Nothing to be newer than.
    expect(
      canCheckLatestRelease(
        gemini({
          agent_type: "custom:goose" as AgentType,
          custom_source: "manual",
        })
      )
    ).toBe(false)
    expect(canCheckLatestRelease(gemini({ registry_version: null }))).toBe(
      false
    )
    // A registry-added custom agent has a real recommended version.
    expect(
      canCheckLatestRelease(
        gemini({
          agent_type: "custom:goose" as AgentType,
          custom_source: "registry",
        })
      )
    ).toBe(true)
  })

  it("offers the release until the installed version reaches it", () => {
    expect(latestReleaseOffer(gemini(), release)).toBe("0.61.0")
    expect(
      latestReleaseOffer(gemini({ installed_version: "0.60.5" }), release)
    ).toBe("0.61.0")
    // A prerelease of the offered version is still below it.
    expect(
      latestReleaseOffer(gemini({ installed_version: "0.61.0-rc.1" }), release)
    ).toBe("0.61.0")
    expect(
      latestReleaseOffer(gemini({ installed_version: "0.61.0" }), release)
    ).toBeNull()
    expect(
      latestReleaseOffer(gemini({ installed_version: "0.62.0" }), release)
    ).toBeNull()
    // Not installed, or installed but unreadable: installing it is exactly
    // what either needs.
    expect(
      latestReleaseOffer(gemini({ installed_version: null }), release)
    ).toBe("0.61.0")
    expect(
      latestReleaseOffer(gemini({ installed_version: "unknown" }), release)
    ).toBe("0.61.0")
    expect(latestReleaseOffer(gemini(), null)).toBeNull()
  })

  it("shares the bottom row with Custom install and never changes the status", () => {
    // At the recommended version: still a pass, but no longer "Already
    // latest" beside an offer of something newer.
    const atPin = buildVersionCheck(gemini(), true, release)
    expect(atPin?.status).toBe("pass")
    expect(atPin?.message).toContain("A newer, unreviewed release is available")
    expect(atPin?.message).not.toContain("Already latest")
    expect(atPin?.fixes.map((fix) => fix.kind)).toEqual(["uninstall_npx"])
    expect(atPin?.footerFixes?.map((fix) => fix.kind)).toEqual([
      "upgrade_latest",
      "custom_install",
    ])
    expect(atPin?.footerFixes?.[0].payload).toBe("0.61.0")

    // Past the pin but short of the release: the same pass state.
    const ahead = buildVersionCheck(
      gemini({ installed_version: "0.60.5" }),
      true,
      release
    )
    expect(ahead?.status).toBe("pass")
    expect(ahead?.message).toContain("A newer, unreviewed release is available")
    expect(footerKinds(gemini({ installed_version: "0.60.5" }))).toEqual([
      "upgrade_latest",
      "custom_install",
    ])

    // Below the pin: the upgrade to the recommended version stays the
    // primary action, and the card stays a warning.
    const behind = buildVersionCheck(
      gemini({ installed_version: "0.59.0" }),
      true,
      release
    )
    expect(behind?.status).toBe("warn")
    expect(behind?.message).toContain("Upgrade available")
    expect(behind?.fixes.map((fix) => fix.kind)).toEqual([
      "upgrade_npx",
      "uninstall_npx",
    ])
    expect(behind?.footerFixes?.map((fix) => fix.kind)).toEqual([
      "upgrade_latest",
      "custom_install",
    ])

    // Unreadable local version: still the warning it was.
    const unreadable = buildVersionCheck(
      gemini({ installed_version: "unknown" }),
      true,
      release
    )
    expect(unreadable?.status).toBe("warn")
    expect(unreadable?.message).toContain("Local version not comparable")
    expect(unreadable?.footerFixes?.[0].kind).toBe("upgrade_latest")

    // Not installed: offered beside Custom install, Install stays primary.
    const missing = buildVersionCheck(
      gemini({ installed_version: null }),
      true,
      release
    )
    expect(missing?.status).toBe("fail")
    expect(missing?.fixes.map((fix) => fix.kind)).toEqual(["install_npx"])
    expect(missing?.footerFixes?.map((fix) => fix.kind)).toEqual([
      "upgrade_latest",
      "custom_install",
    ])
  })

  it("is not offered once installed, nor where it does not apply", () => {
    // Already at the release.
    const reached = buildVersionCheck(
      gemini({ installed_version: "0.61.0" }),
      true,
      release
    )
    expect(reached?.status).toBe("pass")
    expect(reached?.message).toContain("Already latest")
    expect(reached?.footerFixes?.map((fix) => fix.kind)).toEqual([
      "custom_install",
    ])
    // No release found this visit.
    const none = buildVersionCheck(gemini(), true, null)
    expect(none?.message).toContain("Already latest")
    expect(none?.footerFixes?.map((fix) => fix.kind)).toEqual([
      "custom_install",
    ])
    // A manual definition has no recommended version to be newer than.
    expect(
      footerKinds(
        gemini({
          agent_type: "custom:goose" as AgentType,
          custom_source: "manual",
        })
      )
    ).toEqual(["custom_install"])
    // No Custom install, no offer either.
    expect(footerKinds(gemini({ supports_custom_version: false }))).toEqual([])
    expect(footerKinds(gemini({ distribution_type: "uvx" }))).not.toContain(
      "upgrade_latest"
    )
    // Platform unsupported keeps its action-free dead end.
    const unsupported = buildVersionCheck(
      gemini({
        agent_type: "open_code" as AgentType,
        distribution_type: "binary",
        available: false,
      }),
      true,
      release
    )
    expect(unsupported?.fixes).toEqual([])
    expect(unsupported?.footerFixes).toBeUndefined()
  })

  // `hasComparableVersion` lets anything with a digit and a dot through, so a
  // CLI that printed a diagnostic instead of its version lands in the
  // compare-to-pin branches. Pinned so a change there is a deliberate one:
  // the numbers read out of it put it past the pin but below the release,
  // which offers an install over a version codeg cannot read anyway.
  it("treats a diagnostic-looking local version as below the release", () => {
    const check = buildVersionCheck(
      gemini({ installed_version: "error: 1.2 failed" }),
      true,
      release
    )
    expect(check?.status).toBe("pass")
    expect(check?.footerFixes?.[0].kind).toBe("upgrade_latest")
  })

  it("reaches the Version Status card through getAgentChecks", () => {
    const versionCard = (latest?: { version: string } | null) =>
      getAgentChecks(gemini(), undefined, latest).find(
        (check) => check.check_id === "version_status"
      )
    expect(versionCard(release)?.footerFixes?.[0].kind).toBe("upgrade_latest")
    expect(versionCard()?.footerFixes?.map((fix) => fix.kind)).toEqual([
      "custom_install",
    ])
  })

  // A system agent (Kiro CLI) is installed and updated by its own installer:
  // the card reports what was found and never offers install/upgrade/
  // uninstall, which the backend would refuse.
  it("reports a found system agent without any install action", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "kiro" as AgentType,
        distribution_type: "system",
        registry_version: null,
        installed_version: "2.24.1",
        install_url: "https://kiro.dev/docs/getting-started/installation/",
      })
    )
    expect(check?.status).toBe("pass")
    expect(check?.message).toContain("own installer")
    expect(check?.fixes).toEqual([])
  })

  // With a vendor updater, the found install gets an Upgrade that runs it —
  // still no install, uninstall or custom version.
  it("offers the vendor updater as Upgrade when the agent has one", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "kiro" as AgentType,
        distribution_type: "system",
        registry_version: null,
        installed_version: "2.24.1",
        supports_self_update: true,
      })
    )
    expect(check?.status).toBe("pass")
    expect(check?.message).toContain("its own updater")
    expect(check?.fixes.map((fix) => fix.kind)).toEqual(["upgrade_system"])
  })

  it("points a missing system agent at its install guide", () => {
    const url = "https://kiro.dev/docs/getting-started/installation/"
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "kiro" as AgentType,
        distribution_type: "system",
        registry_version: null,
        installed_version: null,
        install_url: url,
      })
    )
    expect(check?.status).toBe("fail")
    expect(check?.fixes).toHaveLength(1)
    expect(check?.fixes[0]).toMatchObject({ kind: "open_url", payload: url })
  })
})

describe("getAgentChecks for a system agent", () => {
  const url = "https://kiro.dev/docs/getting-started/installation/"
  const kiro = (installed_version: string | null) =>
    makeAgent({
      agent_type: "kiro" as AgentType,
      distribution_type: "system",
      registry_version: null,
      installed_version,
      install_url: url,
      supports_self_update: true,
    })
  const preflight = (status: "pass" | "fail"): { result: PreflightResult } => ({
    result: {
      agent_type: "kiro" as AgentType,
      agent_name: "Kiro CLI",
      passed: status === "pass",
      checks: [
        {
          check_id: "system_cli",
          label: "kiro-cli",
          status,
          message: "",
          fixes: [],
        },
      ],
      adapter: null,
    },
  })
  const versionCard = (checks: ReturnType<typeof getAgentChecks>) =>
    checks.find((c) => c.check_id === "version_status")

  // The preflight resolves the binary a launch runs; `--version` coming back
  // empty (a probe that timed out right after an update) does not make the
  // CLI missing, and Upgrade stays on offer.
  it("keeps a found CLI installed when its version could not be read", () => {
    const card = versionCard(getAgentChecks(kiro(null), preflight("pass")))
    expect(card?.status).toBe("pass")
    expect(card?.message).toContain("its own updater")
    expect(card?.fixes.map((fix) => fix.kind)).toEqual(["upgrade_system"])
  })

  // A version left over from before the CLI was removed must not offer an
  // Upgrade the backend can only refuse.
  it("reports a CLI the preflight could not find as missing", () => {
    const card = versionCard(getAgentChecks(kiro("2.24.1"), preflight("fail")))
    expect(card?.status).toBe("fail")
    expect(card?.fixes).toEqual([
      expect.objectContaining({ kind: "open_url", payload: url }),
    ])
  })

  it("goes by the version until the preflight has answered", () => {
    expect(versionCard(getAgentChecks(kiro("2.24.1"), undefined))?.status).toBe(
      "pass"
    )
    expect(versionCard(getAgentChecks(kiro(null), undefined))?.status).toBe(
      "fail"
    )
  })
})

describe("getAgentChecks uv gating", () => {
  const uvMissingPreflight: { result: PreflightResult } = {
    result: {
      agent_type: "hermes" as AgentType,
      agent_name: "Hermes Agent",
      passed: false,
      checks: [
        {
          check_id: "uv_available",
          label: "uv",
          status: "fail",
          message: "uv is not installed",
          fixes: [{ label: "Install uv", kind: "install_uv", payload: "" }],
        },
      ],
      adapter: null,
    },
  }

  // When uv is confirmed missing, the version-status install is blocked AND the
  // actionable "Install uv" fix is present in the same result — never a dead end.
  it("pairs the blocked install with an Install-uv fix when uv is missing", () => {
    const checks = getAgentChecks(
      makeAgent({ distribution_type: "uvx", available: false }),
      uvMissingPreflight
    )

    const versionCheck = checks.find((c) => c.check_id === "version_status")
    expect(versionCheck?.status).toBe("warn")
    expect(fixDisabled(versionCheck!.fixes[0])).toBe(true)

    const hasInstallUv = checks.some((c) =>
      c.fixes.some((fix) => fix.kind === "install_uv")
    )
    expect(hasInstallUv).toBe(true)
  })

  // With no preflight result yet (or an errored one), don't block: that would
  // disable install while the Install-uv button is absent. Show an actionable
  // install instead.
  it("does not block (no dead end) when there is no preflight result", () => {
    const checks = getAgentChecks(
      makeAgent({
        distribution_type: "uvx",
        available: false,
        installed_version: null,
      }),
      undefined
    )

    const versionCheck = checks.find((c) => c.check_id === "version_status")
    expect(versionCheck?.fixes.length).toBeGreaterThan(0)
    const installFix = versionCheck?.fixes.find(
      (fix) => fix.kind === "install_npx"
    )
    expect(installFix).toBeDefined()
    expect(fixDisabled(installFix!)).toBe(false)
  })
})

describe("patchImportantConfigText — Claude custom model option", () => {
  const CLAUDE = "claude_code" as AgentType

  function envOf(configText: string): Record<string, string> {
    if (!configText.trim()) return {}
    const parsed = JSON.parse(configText) as { env?: Record<string, string> }
    return parsed.env ?? {}
  }

  // Binding a Model Provider writes the provider's custom model option into
  // config.env. handleModelProviderSelect forwards the provider's trio values
  // through the patch (authoritative like the five model fields): a defined
  // value is written, an empty/omitted one clears the key.
  it("writes the provider's custom model option trio carried in the bind patch", () => {
    const configText = JSON.stringify({
      env: {
        ANTHROPIC_CUSTOM_MODEL_OPTION: "old/opus",
        ANTHROPIC_CUSTOM_MODEL_OPTION_NAME: "Old Opus",
        ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION: "stale",
      },
    })

    const { configText: next } = patchImportantConfigText(CLAUDE, configText, {
      // The provider supplies both the model fields and the custom option's
      // trio; the bind path forwards them so they overwrite config.env.
      claudeMainModel: "provider-main",
      claudeCustomModelOption: "gw/opus",
      claudeCustomModelOptionName: "GW Opus",
      claudeCustomModelOptionDescription: "via gateway",
    })

    const env = envOf(next)
    expect(env.ANTHROPIC_CUSTOM_MODEL_OPTION).toBe("gw/opus")
    expect(env.ANTHROPIC_CUSTOM_MODEL_OPTION_NAME).toBe("GW Opus")
    expect(env.ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION).toBe("via gateway")
    expect(env.ANTHROPIC_MODEL).toBe("provider-main")
  })

  // Binding a provider that defines no custom option must clear a stale one.
  // handleModelProviderSelect forwards empty strings in that case; both empty
  // and omitted patch values delete the key from config.env.
  it("clears the custom model option when the provider defines none", () => {
    const configText = JSON.stringify({
      env: { ANTHROPIC_CUSTOM_MODEL_OPTION: "gw/opus" },
    })

    // Empty string => authoritative clear (what the bind path sends when
    // claudeModel.customOption is absent).
    const { configText: viaEmpty } = patchImportantConfigText(
      CLAUDE,
      configText,
      {
        claudeMainModel: "provider-main",
        claudeCustomModelOption: "",
        claudeCustomModelOptionName: "",
        claudeCustomModelOptionDescription: "",
      }
    )
    expect(viaEmpty).not.toContain("ANTHROPIC_CUSTOM_MODEL_OPTION")
    expect(envOf(viaEmpty).ANTHROPIC_MODEL).toBe("provider-main")

    // Omitted (undefined) likewise deletes the key.
    const { configText: viaOmit } = patchImportantConfigText(
      CLAUDE,
      configText,
      { claudeMainModel: "provider-main" }
    )
    expect(viaOmit).not.toContain("ANTHROPIC_CUSTOM_MODEL_OPTION")
  })
})

describe("applyClaudeProviderToConfigText — provider-bound stale config", () => {
  function envOf(configText: string): Record<string, string> {
    const parsed = JSON.parse(configText) as { env?: Record<string, string> }
    return parsed.env ?? {}
  }

  // Regression for the config-management save path: a provider bound in an
  // earlier session can leave ANTHROPIC_CUSTOM_MODEL_OPTION* in the on-disk
  // config loaded into configText (handleModelProviderSelect only rewrites it on
  // dropdown change, not on reload). Saving must not persist that stale value —
  // re-deriving from the provider (which omits the custom option) clears it while
  // keeping the provider's model and unrelated keys.
  it("clears a stale custom model option absent from the bound provider", () => {
    const staleConfig = JSON.stringify({
      env: {
        ANTHROPIC_CUSTOM_MODEL_OPTION: "gw/opus-stale",
        ANTHROPIC_CUSTOM_MODEL_OPTION_NAME: "Stale",
        ANTHROPIC_MODEL: "old-main",
        CUSTOM_KEY: "keep-me",
      },
    })

    const next = applyClaudeProviderToConfigText(staleConfig, {
      api_url: "https://gw.example/v1",
      api_key: "sk-x",
      model: JSON.stringify({ main: "prov-main" }), // provider omits the trio
    })

    const env = envOf(next)
    expect(env.ANTHROPIC_CUSTOM_MODEL_OPTION).toBeUndefined()
    expect(env.ANTHROPIC_CUSTOM_MODEL_OPTION_NAME).toBeUndefined()
    expect(env.ANTHROPIC_MODEL).toBe("prov-main") // provider authoritative
    expect(env.ANTHROPIC_BASE_URL).toBe("https://gw.example/v1")
    expect(env.CUSTOM_KEY).toBe("keep-me") // unrelated key preserved
  })

  // When the provider DOES define a custom option, it is written through.
  it("writes the provider's custom model option through", () => {
    const next = applyClaudeProviderToConfigText("", {
      api_url: "https://gw.example/v1",
      api_key: "sk-x",
      model: JSON.stringify({
        main: "prov-main",
        customOption: "gw/opus-preview",
        customOptionName: "GW Opus",
        customOptionDescription: "via gateway",
      }),
    })

    const env = envOf(next)
    expect(env.ANTHROPIC_CUSTOM_MODEL_OPTION).toBe("gw/opus-preview")
    expect(env.ANTHROPIC_CUSTOM_MODEL_OPTION_NAME).toBe("GW Opus")
    expect(env.ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION).toBe("via gateway")
  })

  // The Fable pin is provider-owned like the other model pins: a reload can
  // carry the previous provider's ANTHROPIC_DEFAULT_FABLE_MODEL in the on-disk
  // config, and a save for a provider that pins no Fable model must drop it.
  it("writes the provider's Fable pin and clears a stale one", () => {
    const pinned = applyClaudeProviderToConfigText("", {
      api_url: "https://gw.example/v1",
      api_key: "sk-x",
      model: JSON.stringify({ main: "prov-main", fable: "gw/fable" }),
    })
    expect(envOf(pinned).ANTHROPIC_DEFAULT_FABLE_MODEL).toBe("gw/fable")

    const unpinned = applyClaudeProviderToConfigText(pinned, {
      api_url: "https://gw.example/v1",
      api_key: "sk-x",
      model: JSON.stringify({ main: "prov-main" }),
    })
    expect(envOf(unpinned).ANTHROPIC_DEFAULT_FABLE_MODEL).toBeUndefined()
    expect(envOf(unpinned).ANTHROPIC_MODEL).toBe("prov-main")
  })

  // The hardening toggles are not provider-controlled, so a provider-authoritative
  // rewrite must leave them intact while it overwrites the model keys.
  it("preserves a hardening env flag through the provider rewrite", () => {
    const withFlag = JSON.stringify({
      env: {
        CLAUDE_CODE_ATTRIBUTION_HEADER: "0",
        ANTHROPIC_MODEL: "old-main",
      },
    })
    const next = applyClaudeProviderToConfigText(withFlag, {
      api_url: "https://gw.example/v1",
      api_key: "sk-x",
      model: JSON.stringify({ main: "prov-main" }),
    })
    const env = envOf(next)
    expect(env.CLAUDE_CODE_ATTRIBUTION_HEADER).toBe("0")
    expect(env.ANTHROPIC_MODEL).toBe("prov-main")
  })
})

describe("configTextForClaudeSave — bound-Claude save payload", () => {
  const provider = {
    api_url: "https://gw.example/v1",
    api_key: "sk-x",
    model: JSON.stringify({ main: "prov-main" }), // provider omits the trio
  }

  // Bound Claude + valid config: rewrite to provider-authoritative, clearing a
  // stale custom option loaded from disk.
  it("rewrites valid bound-Claude config to be provider-authoritative", () => {
    const stale = JSON.stringify({
      env: {
        ANTHROPIC_CUSTOM_MODEL_OPTION: "gw/stale",
        ANTHROPIC_MODEL: "old-main",
      },
    })
    const next = configTextForClaudeSave(
      stale,
      "claude_code" as AgentType,
      7,
      provider
    )
    const env = (JSON.parse(next) as { env: Record<string, string> }).env
    expect(env.ANTHROPIC_CUSTOM_MODEL_OPTION).toBeUndefined()
    expect(env.ANTHROPIC_MODEL).toBe("prov-main")
  })

  // Regression (round 4): INVALID config JSON must pass through UNCHANGED so
  // persistConfig surfaces the parse error — otherwise patchImportantConfigText
  // would silently recover it to `{}` and persist provider-derived config over
  // the user's broken edits.
  it("passes invalid config through unchanged so the save surfaces the error", () => {
    const invalid = "{ not valid json"
    expect(
      configTextForClaudeSave(invalid, "claude_code" as AgentType, 7, provider)
    ).toBe(invalid)
  })

  // Non-Claude or unbound agents are never rewritten.
  it("leaves config untouched for unbound or non-Claude agents", () => {
    const cfg = JSON.stringify({ env: { FOO: "bar" } })
    expect(
      configTextForClaudeSave(cfg, "claude_code" as AgentType, null, undefined)
    ).toBe(cfg)
    expect(
      configTextForClaudeSave(cfg, "codex" as AgentType, 7, provider)
    ).toBe(cfg)
  })
})

describe("setClaudeEnvFlagInConfigText — Claude hardening toggles", () => {
  const KEY = "CLAUDE_CODE_ATTRIBUTION_HEADER"

  function envOf(configText: string): Record<string, string> {
    const parsed = JSON.parse(configText) as { env?: Record<string, string> }
    return parsed.env ?? {}
  }

  it("sets the flag value while preserving other env + root keys", () => {
    const base = JSON.stringify({
      model: "opus",
      env: { ANTHROPIC_BASE_URL: "https://gw" },
    })
    const next = setClaudeEnvFlagInConfigText(base, KEY, "1")
    expect(next.recoveredFromInvalid).toBe(false)
    const parsed = JSON.parse(next.configText) as {
      model?: string
      env?: Record<string, string>
    }
    expect(parsed.model).toBe("opus")
    expect(parsed.env?.[KEY]).toBe("1")
    expect(parsed.env?.ANTHROPIC_BASE_URL).toBe("https://gw")
  })

  it("creates the env when the config has none", () => {
    const next = setClaudeEnvFlagInConfigText("", KEY, "0")
    expect(next.recoveredFromInvalid).toBe(false)
    expect(envOf(next.configText)[KEY]).toBe("0")
  })

  it("overwrites an existing value (off → on) and keeps siblings", () => {
    const base = JSON.stringify({
      env: { [KEY]: "0", ANTHROPIC_MODEL: "keep" },
    })
    const next = setClaudeEnvFlagInConfigText(base, KEY, "1")
    const env = envOf(next.configText)
    expect(env[KEY]).toBe("1")
    expect(env.ANTHROPIC_MODEL).toBe("keep")
  })

  it("recovers from invalid JSON and writes a fresh config", () => {
    const next = setClaudeEnvFlagInConfigText("{ not json", KEY, "1")
    expect(next.recoveredFromInvalid).toBe(true)
    expect(envOf(next.configText)[KEY]).toBe("1")
  })
})

describe("buildMergeConfigPayload — merge-strategy save diff", () => {
  const KEY = "CLAUDE_CODE_ATTRIBUTION_HEADER"

  // Toggling off the only flag empties configText; the diff against the original
  // must still emit env: null so the backend merge deletes it from disk.
  it("nulls a removed env key when the config emptied out", () => {
    const original = JSON.stringify({ env: { [KEY]: "0" } })
    const payload = buildMergeConfigPayload("", original)
    expect(payload).not.toBeNull()
    expect(JSON.parse(payload as string)).toEqual({ env: null })
  })

  it("returns null when both current and original are empty", () => {
    expect(buildMergeConfigPayload("", null)).toBeNull()
    expect(buildMergeConfigPayload("", "")).toBeNull()
  })

  it("nulls only the removed key when siblings remain", () => {
    const original = JSON.stringify({ env: { [KEY]: "0", OTHER: "x" } })
    const current = JSON.stringify({ env: { OTHER: "x" } })
    const payload = buildMergeConfigPayload(current, original)
    expect(JSON.parse(payload as string)).toEqual({
      env: { OTHER: "x", [KEY]: null },
    })
  })

  it("passes a fresh config through with no null patches", () => {
    const current = JSON.stringify({ env: { [KEY]: "0" } })
    const payload = buildMergeConfigPayload(current, null)
    expect(JSON.parse(payload as string)).toEqual({ env: { [KEY]: "0" } })
  })
})

describe("materializeClaudeHardeningFlags — save-time toggle defaults", () => {
  const ATTR = "CLAUDE_CODE_ATTRIBUTION_HEADER"
  const TRAFFIC = "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"

  function envOf(configText: string): Record<string, string> {
    const parsed = JSON.parse(configText) as { env?: Record<string, string> }
    return parsed.env ?? {}
  }

  // Fresh config + the intended defaults: don't send the header ("0"), disable
  // telemetry ("1") — written into BOTH the native config env and envText.
  it("writes both flags per the defaults into config env and envText", () => {
    const { configText, envText } = materializeClaudeHardeningFlags("", "", {
      sendAttributionHeader: false,
      disableNonessentialTraffic: true,
    })
    const env = envOf(configText)
    expect(env[ATTR]).toBe("0")
    expect(env[TRAFFIC]).toBe("1")
    expect(envText).toContain(`${ATTR}=0`)
    expect(envText).toContain(`${TRAFFIC}=1`)
  })

  it("writes both on when both toggles are enabled, preserving other keys", () => {
    const base = JSON.stringify({ model: "opus", env: { KEEP: "y" } })
    const { configText, envText } = materializeClaudeHardeningFlags(
      base,
      "KEEP=y",
      { sendAttributionHeader: true, disableNonessentialTraffic: true }
    )
    const parsed = JSON.parse(configText) as {
      model?: string
      env?: Record<string, string>
    }
    expect(parsed.model).toBe("opus")
    expect(parsed.env?.[ATTR]).toBe("1")
    expect(parsed.env?.[TRAFFIC]).toBe("1")
    expect(parsed.env?.KEEP).toBe("y")
    expect(envText).toContain("KEEP=y")
    expect(envText).toContain(`${ATTR}=1`)
  })

  // Regression: invalid JSON must be returned UNCHANGED (never recovered to a
  // minimal {env}), so persistConfig rejects it instead of the merge diff
  // deleting every other on-disk key.
  it("leaves invalid config JSON untouched (no recovery, no data loss)", () => {
    const invalid = "{ not valid json"
    const { configText, envText } = materializeClaudeHardeningFlags(
      invalid,
      "EXISTING=1",
      { sendAttributionHeader: false, disableNonessentialTraffic: true }
    )
    expect(configText).toBe(invalid)
    expect(envText).toBe("EXISTING=1")
  })
})

describe("patchCodexConfigTomlText — codeg's requires_openai_auth default", () => {
  /** Read `model_providers.codeg.requires_openai_auth` back out of a result. */
  function authFlagOf(configTomlText: string): boolean | undefined {
    const parsed = parseTomlDocument(configTomlText) as {
      model_providers?: Record<string, { requires_openai_auth?: unknown }>
    }
    const value = parsed.model_providers?.codeg?.requires_openai_auth
    return typeof value === "boolean" ? value : undefined
  }

  // The three structured controls that reach ensureCodexProviderDefaults. Each
  // must behave identically — the bug in issue #406 fired through all of them.
  const ENTRY_POINTS: Array<{
    label: string
    patch: Parameters<typeof patchCodexConfigTomlText>[1]
  }> = [
    { label: "API base URL", patch: { apiBaseUrl: "https://new.example/v1" } },
    { label: "WebSocket toggle", patch: { supportsWebsockets: true } },
    { label: "model provider", patch: { modelProvider: "codeg" } },
  ]

  const BOUND_PROVIDER = [
    'model_provider = "codeg"',
    "",
    "[model_providers.codeg]",
    'base_url = "https://old.example/v1"',
    'name = "codeg"',
    'wire_api = "responses"',
  ].join("\n")

  for (const { label, patch } of ENTRY_POINTS) {
    describe(`via the ${label} control`, () => {
      it("keeps an explicit false", () => {
        const toml = `${BOUND_PROVIDER}\nrequires_openai_auth = false\n`
        expect(authFlagOf(patchCodexConfigTomlText(toml, patch))).toBe(false)
      })

      it("keeps an explicit true", () => {
        const toml = `${BOUND_PROVIDER}\nrequires_openai_auth = true\n`
        expect(authFlagOf(patchCodexConfigTomlText(toml, patch))).toBe(true)
      })

      it("supplies the default when the field is absent", () => {
        expect(
          authFlagOf(patchCodexConfigTomlText(BOUND_PROVIDER, patch))
        ).toBe(true)
      })

      it("seeds a brand-new provider from an empty config", () => {
        expect(authFlagOf(patchCodexConfigTomlText("", patch))).toBe(true)
      })

      it("stands down for a provider using actor authorization", () => {
        const toml = [
          BOUND_PROVIDER,
          "",
          "[model_providers.codeg.http_headers]",
          'x-openai-actor-authorization = "local-image-extension"',
        ].join("\n")
        expect(
          authFlagOf(patchCodexConfigTomlText(toml, patch))
        ).toBeUndefined()
      })
    })
  }

  const ENTRY = ENTRY_POINTS[0].patch

  it("preserves user comments around the managed provider", () => {
    const toml = [
      "# my hand-written codex config",
      'model_provider = "codeg"',
      "",
      "[model_providers.codeg]",
      'base_url = "https://old.example/v1"',
      "# keep the actor-authorization arrangement intact",
      "requires_openai_auth = false",
    ].join("\n")
    const result = patchCodexConfigTomlText(toml, ENTRY)
    expect(result).toContain("# my hand-written codex config")
    expect(result).toContain(
      "# keep the actor-authorization arrangement intact"
    )
    expect(authFlagOf(result)).toBe(false)
  })

  it("matches the actor-authorization header case-insensitively", () => {
    const toml = [
      BOUND_PROVIDER,
      "",
      "[model_providers.codeg.http_headers]",
      'X-OpenAI-Actor-Authorization = "local-image-extension"',
    ].join("\n")
    expect(authFlagOf(patchCodexConfigTomlText(toml, ENTRY))).toBeUndefined()
  })

  it("reads the header out of an inline table too", () => {
    const toml = [
      'model_provider = "codeg"',
      "",
      "[model_providers.codeg]",
      'base_url = "https://old.example/v1"',
      'http_headers = { "x-openai-actor-authorization" = "local-image-extension" }',
    ].join("\n")
    expect(authFlagOf(patchCodexConfigTomlText(toml, ENTRY))).toBeUndefined()
  })

  // Asserted on the text, not the parse: the text writers predate this change
  // and cannot patch a provider spelled with root-level dotted keys — they
  // append a `[model_providers.codeg]` section that redefines the same table.
  // That limitation is pre-existing and out of scope here; what matters is
  // that the header is still recognized, so no auth default is added.
  it("reads the header out of a root-level dotted key too", () => {
    const toml = [
      'model_provider = "codeg"',
      'model_providers.codeg.base_url = "https://old.example/v1"',
      'model_providers.codeg.http_headers."x-openai-actor-authorization" = "local-image-extension"',
    ].join("\n")
    expect(patchCodexConfigTomlText(toml, ENTRY)).not.toContain(
      "requires_openai_auth"
    )
  })

  // Upstream's predicate is `!value.trim().is_empty()`, so a blank header does
  // NOT enable actor authorization and the default still applies.
  it("ignores an actor-authorization header with a blank value", () => {
    const toml = [
      BOUND_PROVIDER,
      "",
      "[model_providers.codeg.http_headers]",
      'x-openai-actor-authorization = "   "',
    ].join("\n")
    expect(authFlagOf(patchCodexConfigTomlText(toml, ENTRY))).toBe(true)
  })

  it("never rewrites an explicit true that sits beside the header", () => {
    const toml = [
      BOUND_PROVIDER,
      "requires_openai_auth = true",
      "",
      "[model_providers.codeg.http_headers]",
      'x-openai-actor-authorization = "local-image-extension"',
    ].join("\n")
    expect(authFlagOf(patchCodexConfigTomlText(toml, ENTRY))).toBe(true)
  })

  it("ignores another provider's actor-authorization header", () => {
    const toml = [
      BOUND_PROVIDER,
      "",
      "[model_providers.other.http_headers]",
      'x-openai-actor-authorization = "local-image-extension"',
    ].join("\n")
    expect(authFlagOf(patchCodexConfigTomlText(toml, ENTRY))).toBe(true)
  })

  // Regression (review round 1): `"http_headers.x-..." = "v"` is ONE literal
  // key, not an http_headers sub-table. Mistaking it for the nested path would
  // suppress the default and break codeg's own auth.json-based auth.
  it("does not mistake a quoted dotted key for the header table", () => {
    const toml = [
      BOUND_PROVIDER,
      '"http_headers.x-openai-actor-authorization" = "local-image-extension"',
    ].join("\n")
    expect(authFlagOf(patchCodexConfigTomlText(toml, ENTRY))).toBe(true)
  })

  // Regression (review round 2): an escaped key still declares the field, so
  // writing the default would produce a duplicate-key TOML the backend rejects.
  it("recognizes a field declared through an escaped quoted key", () => {
    const toml = [BOUND_PROVIDER, '"requires\\u005fopenai_auth" = false'].join(
      "\n"
    )
    const result = patchCodexConfigTomlText(toml, ENTRY)
    expect(authFlagOf(result)).toBe(false)
    expect(() => parseTomlDocument(result)).not.toThrow()
  })

  // A draft can be mid-edit in the raw editor. We cannot tell what is declared,
  // so we touch nothing — the backend refuses to persist invalid TOML anyway.
  it("leaves an unparsable draft's auth field alone", () => {
    const toml = [BOUND_PROVIDER, 'base_url = "unterminated'].join("\n")
    const result = patchCodexConfigTomlText(toml, ENTRY)
    expect(result).not.toContain("requires_openai_auth")
  })
})

// The panel used to ship a Reasoning Effort dropdown, and the writer rewrote
// `model_reasoning_effort` on EVERY patch with "high" as the parse default. So
// touching any unrelated control injected a key the user never asked for and
// silently overrode codex's own per-model default. The control is gone and the
// key is no longer managed here — it belongs to the raw config.toml editor.
describe("codex model_reasoning_effort is not managed by the panel", () => {
  const KEY = "model_reasoning_effort"

  it("does not inject the key when another control moves", () => {
    for (const patch of [
      { model: "gpt-5" },
      { apiBaseUrl: "https://api.example/v1" },
      { supportsWebsockets: true },
      { defaultModeRequestUserInput: true },
    ]) {
      expect(patchCodexConfigTomlText("", patch)).not.toContain(KEY)
    }
  })

  it("leaves a hand-written value untouched", () => {
    const toml = ['model = "gpt-5"', `${KEY} = "low"`].join("\n")
    const result = patchCodexConfigTomlText(toml, { supportsWebsockets: true })
    expect(result).toContain(`${KEY} = "low"`)
  })
})

describe("codex [features].default_mode_request_user_input toggle", () => {
  const KEY = "default_mode_request_user_input"

  /** What the panel's Switch will show after writing `configTomlText`. */
  function readsBackAs(configTomlText: string): boolean {
    return extractCodexImportantValues("", configTomlText)
      .defaultModeRequestUserInput
  }

  it("is off for a config that never mentions the flag", () => {
    expect(readsBackAs('model = "gpt-5"')).toBe(false)
    expect(readsBackAs("")).toBe(false)
  })

  it("writes the key and reads it straight back", () => {
    const result = patchCodexConfigTomlText("", {
      defaultModeRequestUserInput: true,
    })
    expect(result).toContain(`${KEY} = true`)
    expect(readsBackAs(result)).toBe(true)
  })

  it("reads a hand-written flag in either TOML spelling", () => {
    expect(readsBackAs(`[features]\n${KEY} = true\n`)).toBe(true)
    expect(readsBackAs(`features.${KEY} = true\n`)).toBe(true)
  })

  // The panel ships a raw config.toml editor, so the dotted spelling is
  // reachable by hand even though `codex features enable` writes the section
  // form. It has to WRITE as well as read, or the switch is a lie: TOML cannot
  // hold `features.x = true` and `[features]` at once — the header is a hard
  // "trying to redefine an already defined table" error — so a half-supported
  // dotted key either snaps back on OFF or produces a file the backend refuses.
  describe("the dotted spelling round-trips, not just reads", () => {
    it("clears a dotted flag when switched off", () => {
      const off = patchCodexConfigTomlText(
        `model = "gpt-5"\nfeatures.${KEY} = true\n`,
        { defaultModeRequestUserInput: false }
      )
      expect(off).not.toContain(KEY)
      expect(readsBackAs(off)).toBe(false)
    })

    it("replaces a dotted flag instead of colliding with it", () => {
      const on = patchCodexConfigTomlText(
        `model = "gpt-5"\nfeatures.${KEY} = false\n`,
        { defaultModeRequestUserInput: true }
      )
      expect(() => parseTomlDocument(on)).not.toThrow()
      expect(
        (parseTomlDocument(on) as { features?: Record<string, unknown> })
          .features
      ).toEqual({ [KEY]: true })
      expect(readsBackAs(on)).toBe(true)
    })

    // `features.x` under `[model_providers.codeg]` is
    // `model_providers.codeg.features.x` — a key codex ignores. Reading it
    // would show a value no save could ever clear.
    it("ignores the same text nested inside another section", () => {
      expect(
        readsBackAs(
          `model_provider = "codeg"\n\n[model_providers.codeg]\nfeatures.${KEY} = true\n`
        )
      ).toBe(false)
    })

    // A dotted SIBLING also defines the `features` table implicitly, so
    // opening a `[features]` header next to it is the same redefinition error.
    // Join the sibling's spelling instead — and leave the sibling itself, which
    // is somebody else's setting, exactly where it is.
    it("joins a dotted sibling instead of opening a colliding section", () => {
      const src = `model = "gpt-5"\nfeatures.skills = true\nfeatures.${KEY} = false\n`
      const on = patchCodexConfigTomlText(src, {
        defaultModeRequestUserInput: true,
      })
      expect(() => parseTomlDocument(on)).not.toThrow()
      expect(
        (parseTomlDocument(on) as { features?: Record<string, unknown> })
          .features
      ).toEqual({ skills: true, [KEY]: true })

      const off = patchCodexConfigTomlText(on, {
        defaultModeRequestUserInput: false,
      })
      expect(() => parseTomlDocument(off)).not.toThrow()
      expect(
        (parseTomlDocument(off) as { features?: Record<string, unknown> })
          .features
      ).toEqual({ skills: true })
    })
  })

  // TOML allows a comment after a table header. Treating `[features] # flags`
  // as an ordinary line makes the scanner miss the table entirely, so an upsert
  // opens a second one and the file stops parsing — and a root-scoped scan runs
  // on past the header into a table it must not touch.
  describe("headers carrying a trailing comment are still headers", () => {
    it("reuses a commented [features] instead of duplicating it", () => {
      const src = `model = "gpt-5"\n\n[features] # flags\nskills = true\n`
      const out = patchCodexConfigTomlText(src, {
        defaultModeRequestUserInput: true,
      })
      expect(() => parseTomlDocument(out)).not.toThrow()
      // Exactly one header line, and it is still the user's commented one.
      const headers = out
        .split("\n")
        .filter((line) => /^\s*\[features\]/.test(line))
      expect(headers).toEqual(["[features] # flags"])
    })

    it("does not reach past one into another table's keys", () => {
      const src = `model = "gpt-5"\n\n[model_providers.codeg] # my gateway\nfeatures.${KEY} = true\n`
      // Nested, so the switch reads off — and switching it off must not go
      // delete the provider-local key it never owned.
      expect(readsBackAs(src)).toBe(false)
      const off = patchCodexConfigTomlText(src, {
        defaultModeRequestUserInput: false,
      })
      expect(off).toContain(`features.${KEY} = true`)
      expect(() => parseTomlDocument(off)).not.toThrow()
    })
  })

  // Upstream's default is false, so "off" removes the key rather than writing
  // `= false`. Writing false would be equivalent to codex but would leave an
  // under-development flag pinned in a config the user opted out of.
  it("removes the key instead of writing false", () => {
    const on = patchCodexConfigTomlText("", {
      defaultModeRequestUserInput: true,
    })
    const off = patchCodexConfigTomlText(on, {
      defaultModeRequestUserInput: false,
    })
    expect(off).not.toContain(KEY)
    expect(readsBackAs(off)).toBe(false)
  })

  it("shares [features] with another key without disturbing it", () => {
    const withSkills = "[features]\nskills = true\n"
    const both = patchCodexConfigTomlText(withSkills, {
      defaultModeRequestUserInput: true,
    })
    const features = (
      parseTomlDocument(both) as { features?: Record<string, unknown> }
    ).features
    expect(features).toMatchObject({ skills: true, [KEY]: true })

    // Turning this one off must not take `skills` — or the section — with it.
    const onlySkills = patchCodexConfigTomlText(both, {
      defaultModeRequestUserInput: false,
    })
    expect(
      (parseTomlDocument(onlySkills) as { features?: Record<string, unknown> })
        .features
    ).toEqual({ skills: true })
  })

  // `[features].responses_websockets_v2` shares this table, but codex retired
  // it in 0.116.0 and the panel no longer manages it: turning on questions
  // must neither conjure it from the provider's `supports_websockets` (as the
  // writer once did on every patch) nor drop one the user still has.
  it("neither adds nor drops the retired websocket feature key", () => {
    const toml = [
      'model_provider = "codeg"',
      "",
      "[model_providers.codeg]",
      'base_url = "https://example.test/v1"',
      "supports_websockets = true",
    ].join("\n")
    const result = patchCodexConfigTomlText(toml, {
      defaultModeRequestUserInput: true,
    })
    expect(
      (parseTomlDocument(result) as { features?: Record<string, unknown> })
        .features
    ).toEqual({ [KEY]: true })
    expect(readsBackAs(result)).toBe(true)

    const handWritten = `${toml}\n\n[features]\nresponses_websockets_v2 = true\n`
    const kept = patchCodexConfigTomlText(handWritten, {
      defaultModeRequestUserInput: true,
    })
    expect(
      (parseTomlDocument(kept) as { features?: Record<string, unknown> })
        .features
    ).toEqual({ responses_websockets_v2: true, [KEY]: true })
  })
})

// Since codex 0.116.0 the WebSocket transport follows the active provider's
// `supports_websockets` alone; `[features].responses_websockets_v2` is a
// `Stage::Removed` no-op. The switch must read and write exactly that key.
describe("codex WebSocket switch follows supports_websockets alone", () => {
  function websocketsOf(configTomlText: string): boolean {
    return extractCodexImportantValues("", configTomlText).supportsWebsockets
  }

  const BOUND = [
    'model_provider = "codeg"',
    "",
    "[model_providers.codeg]",
    'base_url = "https://example.test/v1"',
  ].join("\n")

  // The panel used to fall back to the feature key and show the switch on,
  // while codex — which ignores that key — kept talking HTTPS.
  it("reads off when only the retired feature key is set", () => {
    expect(
      websocketsOf(`${BOUND}\n\n[features]\nresponses_websockets_v2 = true\n`)
    ).toBe(false)
    expect(
      websocketsOf(
        'model = "gpt-5"\n\n[features]\nresponses_websockets_v2 = true\n'
      )
    ).toBe(false)
  })

  it("reads the active provider's key", () => {
    expect(websocketsOf(`${BOUND}\nsupports_websockets = true\n`)).toBe(true)
    expect(websocketsOf(`${BOUND}\nsupports_websockets = false\n`)).toBe(false)
    // Another provider's key is not the active one's.
    expect(
      websocketsOf(
        `${BOUND}\n\n[model_providers.other]\nsupports_websockets = true\n`
      )
    ).toBe(false)
  })

  it("writes only the provider key when switched on", () => {
    const on = patchCodexConfigTomlText(BOUND, {
      modelProvider: "codeg",
      supportsWebsockets: true,
    })
    expect(websocketsOf(on)).toBe(true)
    const parsed = parseTomlDocument(on) as {
      features?: unknown
      model_providers?: Record<string, Record<string, unknown>>
    }
    expect(parsed.model_providers?.codeg?.supports_websockets).toBe(true)
    expect(parsed.features).toBeUndefined()
  })

  // Absent is codex's default (`serde(default)` false), so "off" removes the
  // key like the other switches instead of pinning `= false`.
  it("removes the provider key when switched off", () => {
    const on = `${BOUND}\nsupports_websockets = true\n`
    const off = patchCodexConfigTomlText(on, {
      modelProvider: "codeg",
      supportsWebsockets: false,
    })
    expect(websocketsOf(off)).toBe(false)
    expect(off).not.toContain("supports_websockets")
  })

  // Cleaning the retired key is the obsolete-keys notice's job, not a side
  // effect of the switch.
  it("leaves a hand-written feature key alone in either direction", () => {
    const src = `${BOUND}\n\n[features]\nresponses_websockets_v2 = true\n`
    for (const supportsWebsockets of [true, false]) {
      const out = patchCodexConfigTomlText(src, {
        modelProvider: "codeg",
        supportsWebsockets,
      })
      expect(out).toContain("responses_websockets_v2 = true")
    }
  })

  for (const [label, patch] of [
    ["the questions toggle", { defaultModeRequestUserInput: true }],
    ["the model field", { model: "gpt-5.5" }],
    ["the base URL field", { apiBaseUrl: "https://other.test/v1" }],
  ] as const) {
    it(`is not touched by ${label}`, () => {
      const src = `${BOUND}\nsupports_websockets = true\n`
      const after = patchCodexConfigTomlText(src, patch)
      expect(websocketsOf(after)).toBe(true)
      expect(after).not.toContain("responses_websockets_v2")
    })
  }

  // A header may carry a trailing comment. The provider writers matched
  // headers exactly, so they missed a commented provider header (and appended
  // a second `[model_providers.codeg]`, which TOML rejects) and a commented
  // NEXT header (and wrote the key into that other table).
  it("finds a provider header that carries a comment", () => {
    const src = [
      'model_provider = "codeg"',
      "",
      "[model_providers.codeg] # my gateway",
      'base_url = "https://example.test/v1"',
    ].join("\n")
    const on = patchCodexConfigTomlText(src, {
      modelProvider: "codeg",
      supportsWebsockets: true,
    })
    expect(() => parseTomlDocument(on)).not.toThrow()
    expect(on.match(/\[model_providers\.codeg\]/g)).toHaveLength(1)
    expect(websocketsOf(on)).toBe(true)
  })

  it("stops at a following header that carries a comment", () => {
    const src = [
      'model_provider = "codeg"',
      "",
      "[model_providers.codeg]",
      'base_url = "https://example.test/v1"',
      "",
      "[features] # flags",
      "default_mode_request_user_input = true",
    ].join("\n")
    const on = patchCodexConfigTomlText(src, {
      modelProvider: "codeg",
      supportsWebsockets: true,
    })
    const parsed = parseTomlDocument(on) as {
      features?: Record<string, unknown>
      model_providers?: Record<string, Record<string, unknown>>
    }
    expect(parsed.model_providers?.codeg?.supports_websockets).toBe(true)
    expect(parsed.features).toEqual({ default_mode_request_user_input: true })

    const moved = patchCodexConfigTomlText(src, {
      modelProvider: "codeg",
      apiBaseUrl: "https://moved.test/v1",
    })
    const movedParsed = parseTomlDocument(moved) as {
      features?: Record<string, unknown>
      model_providers?: Record<string, Record<string, unknown>>
    }
    expect(movedParsed.model_providers?.codeg?.base_url).toBe(
      "https://moved.test/v1"
    )
    expect(movedParsed.features).toEqual({
      default_mode_request_user_input: true,
    })
  })
})

describe("Claude thinking summaries — CLAUDE_CODE_THINKING_DISPLAY in the adapter's env", () => {
  const KEY = "CLAUDE_CODE_THINKING_DISPLAY"

  it("is on only for the exact value claude-agent-acp reads", () => {
    expect(claudeThinkingSummariesEnabled("")).toBe(false)
    expect(claudeThinkingSummariesEnabled("ANTHROPIC_MODEL=opus")).toBe(false)
    // The adapter takes `summarized` or `omitted` verbatim and ignores
    // anything else, which leaves Claude Code's own default in place.
    expect(claudeThinkingSummariesEnabled(`${KEY}=omitted`)).toBe(false)
    expect(claudeThinkingSummariesEnabled(`${KEY}=Summarized`)).toBe(false)
    // Trimmed, as the saved env is.
    expect(claudeThinkingSummariesEnabled(`${KEY} = summarized `)).toBe(true)
  })

  it("round-trips on and off, keeping the other variables", () => {
    const on = setClaudeThinkingSummaries("ANTHROPIC_MODEL=opus", true)
    expect(on).toBe(`ANTHROPIC_MODEL=opus\n${KEY}=summarized`)
    expect(claudeThinkingSummariesEnabled(on)).toBe(true)

    // Off removes the key, so Claude Code's default display applies again:
    // `omitted` would hide the notes it writes between tool calls as well.
    const off = setClaudeThinkingSummaries(on, false)
    expect(off).toBe("ANTHROPIC_MODEL=opus")
    expect(claudeThinkingSummariesEnabled(off)).toBe(false)
  })

  it("replaces a value typed by hand when turned on", () => {
    expect(setClaudeThinkingSummaries(`${KEY}=omitted\nX=1`, true)).toBe(
      `${KEY}=summarized\nX=1`
    )
  })
})

describe("host-tools toggle — hand the fs/terminal channels back to the agent", () => {
  const KEY = "CODEG_ACP_HOST_TOOLS"

  it("is off for an agent that has never touched the knob", () => {
    expect(hostToolsAgentModeEnabled("")).toBe(false)
    expect(hostToolsAgentModeEnabled("XAI_API_KEY=abc")).toBe(false)
  })

  it("round-trips on and back off", () => {
    const on = setHostToolsAgentMode("XAI_API_KEY=abc", true)
    expect(on).toContain(`${KEY}=agent`)
    expect(hostToolsAgentModeEnabled(on)).toBe(true)

    // Off writes an EXPLICIT `default` rather than deleting the key. Deleting
    // would let a process-wide `CODEG_ACP_HOST_TOOLS=agent` keep winning, so
    // the switch could not turn the mode off at all — it would read false
    // while the next connection still withheld the channels.
    const off = setHostToolsAgentMode(on, false)
    expect(off).toContain(`${KEY}=default`)
    expect(hostToolsAgentModeEnabled(off)).toBe(false)
    expect(off).toContain("XAI_API_KEY=abc")
  })

  it("leaves the agent's other env vars alone", () => {
    const before = "XAI_API_KEY=abc\nGROK_HOME=/tmp/grok"
    const after = setHostToolsAgentMode(before, true)
    expect(after).toContain("XAI_API_KEY=abc")
    expect(after).toContain("GROK_HOME=/tmp/grok")
  })

  it("reads only the exact sentinel, matching the Rust resolver", () => {
    // The backend fails OPEN on an unrecognized value (a typo must look like a
    // typo, not like a silently disabled terminal), so the switch must render
    // unchecked for anything that is not literally `agent`.
    expect(hostToolsAgentModeEnabled(`${KEY}=default`)).toBe(false)
    expect(hostToolsAgentModeEnabled(`${KEY}=Agent`)).toBe(false)
    expect(hostToolsAgentModeEnabled(`${KEY}=off`)).toBe(false)
    expect(hostToolsAgentModeEnabled(`${KEY}=`)).toBe(false)
    // Trimmed, though — `parseEnvText` trims, and so does the backend.
    expect(hostToolsAgentModeEnabled(`${KEY} = agent `)).toBe(true)
  })

  it("does not double up when toggled on twice", () => {
    const once = setHostToolsAgentMode("", true)
    const twice = setHostToolsAgentMode(once, true)
    expect(twice).toBe(once)
    expect(twice.match(new RegExp(KEY, "g"))).toHaveLength(1)
  })

  it("overrides an inherited value in both directions", () => {
    // The backend resolves env_json first, then codeg's process env. Whatever
    // the operator exported, one flip of the switch must decide the outcome —
    // so both states write an explicit value and neither leaves the key absent.
    const off = setHostToolsAgentMode("", false)
    expect(off).toBe(`${KEY}=default`)
    expect(hostToolsAgentModeEnabled(off)).toBe(false)
    expect(hostToolsAgentModeEnabled(setHostToolsAgentMode(off, true))).toBe(
      true
    )
  })
})

describe("rebaseDeepSeekDraft", () => {
  // Only the fields this helper reads or writes; the rest of AgentDraft is
  // spread through untouched, which the identity assertion below pins.
  const draftOf = (envText: string) =>
    ({
      envText,
      apiBaseUrl: "",
      apiKey: "",
      model: "",
      enabled: true,
      configText: "",
    }) as unknown as Parameters<typeof rebaseDeepSeekDraft>[0]

  it("folds the panel's keys in while leaving every other key alone", () => {
    // The window's draft still holds the key it saw before another window
    // saved a new one; the enable switch would persist this text wholesale.
    //
    // `DEEPSEEK_ACP_MODEL` is NOT a panel key — the panel shows no model field
    // and never writes one, so the raw editor's line stays exactly as typed
    // even when the persisted env disagrees with it.
    const draft = draftOf(
      "DEEPSEEK_API_KEY=sk-old\nDEEPSEEK_ACP_MODEL=deepseek-v4-flash\nSOMETHING_ELSE=keep-me"
    )
    const agent = makeAgent({
      agent_type: "deepseek" as AgentType,
      env: {
        DEEPSEEK_API_KEY: "sk-new",
        DEEPSEEK_ACP_MODEL: "deepseek-v4-pro",
      },
    })

    const next = rebaseDeepSeekDraft(draft, agent)
    const lines = next.envText.split("\n").sort()
    expect(lines).toEqual([
      "DEEPSEEK_ACP_MODEL=deepseek-v4-flash",
      "DEEPSEEK_API_KEY=sk-new",
      "SOMETHING_ELSE=keep-me",
    ])
    // The structured mirrors are recomputed from the patched text.
    expect(next.apiKey).toBe("sk-new")
    expect(next.model).toBe("deepseek-v4-flash")
  })

  it("does not rebase for a model-only change", () => {
    // The model is not a panel key, so a model that moved elsewhere is not a
    // reason to rewrite the draft (and risk a half-typed line in it).
    const draft = draftOf("DEEPSEEK_ACP_MODEL=deepseek-v4-flash\nKEEP=1")
    const agent = makeAgent({
      agent_type: "deepseek" as AgentType,
      env: { DEEPSEEK_ACP_MODEL: "deepseek-v4-pro" },
    })
    expect(rebaseDeepSeekDraft(draft, agent)).toBe(draft)
  })

  it("deletes a panel key the persisted env no longer has", () => {
    const draft = draftOf("DEEPSEEK_BASE_URL=https://old.example.com\nKEEP=1")
    const agent = makeAgent({ agent_type: "deepseek" as AgentType, env: {} })
    expect(rebaseDeepSeekDraft(draft, agent).envText).toBe("KEEP=1")
  })

  it("returns the SAME object when nothing moved", () => {
    // A no-op refresh must not invalidate the draft identity.
    const draft = draftOf("DEEPSEEK_API_KEY=sk-1\nOTHER=2")
    const agent = makeAgent({
      agent_type: "deepseek" as AgentType,
      env: { DEEPSEEK_API_KEY: "sk-1", OTHER: "ignored" },
    })
    expect(rebaseDeepSeekDraft(draft, agent)).toBe(draft)
  })

  it("keeps comments and half-typed lines when a key DID move", () => {
    // The patch is textual: only the lines it owns are rewritten. A parse-and-
    // reserialize would drop all three of these, and this rebase runs on the
    // refresh that follows the panel's own save — i.e. while the user may well
    // be typing in the raw editor next to it.
    const draft = draftOf(
      "# proxy for the office network\nDEEPSEEK_API_KEY=sk-old\n\nNEW_PROXY\nKEEP=1"
    )
    const agent = makeAgent({
      agent_type: "deepseek" as AgentType,
      env: { DEEPSEEK_API_KEY: "sk-new" },
    })
    expect(rebaseDeepSeekDraft(draft, agent).envText).toBe(
      "# proxy for the office network\nDEEPSEEK_API_KEY=sk-new\n\nNEW_PROXY\nKEEP=1"
    )
  })

  it("survives an env var named after an Object.prototype member", () => {
    // `constructor`, `toString` and friends are legal env var names, and a
    // plain object answers `in` for all of them — reading one back yields a
    // function where a string was expected and throws mid-patch, after the
    // backend has already committed the save this rebase follows.
    const draft = draftOf(
      "constructor=keep\ntoString=keep\nDEEPSEEK_API_KEY=old"
    )
    const agent = makeAgent({
      agent_type: "deepseek" as AgentType,
      env: { DEEPSEEK_API_KEY: "sk-new" },
    })
    expect(rebaseDeepSeekDraft(draft, agent).envText).toBe(
      "constructor=keep\ntoString=keep\nDEEPSEEK_API_KEY=sk-new"
    )
  })

  it("appends a new key above a trailing blank line", () => {
    // That blank line is usually the one the user just pressed Enter on.
    const draft = draftOf("KEEP=1\n")
    const agent = makeAgent({
      agent_type: "deepseek" as AgentType,
      env: { DEEPSEEK_API_KEY: "sk-1" },
    })
    expect(rebaseDeepSeekDraft(draft, agent).envText).toBe(
      "KEEP=1\nDEEPSEEK_API_KEY=sk-1\n"
    )
  })

  it("treats a present-but-empty key as different from a missing one", () => {
    // `patchEnvText` deletes a key whose persisted value is empty, so `KEY=`
    // left in the draft IS a difference. The enable switch persists the draft
    // wholesale, and an empty DEEPSEEK_BASE_URL is not "use the default" — it
    // is an empty endpoint, which the adapter turns into an unusable URL.
    const draft = draftOf("DEEPSEEK_BASE_URL=\nKEEP=1")
    const agent = makeAgent({ agent_type: "deepseek" as AgentType, env: {} })
    expect(rebaseDeepSeekDraft(draft, agent).envText).toBe("KEEP=1")
  })

  it("leaves a draft mid-edit alone when no panel key moved", () => {
    // The rebase runs on every `refreshAgents`, including the one after an
    // unrelated save. Folding the keys in reparses and reserializes the whole
    // text, which drops comments, blank lines and a half-typed key — so the
    // decision has to be made on the VALUES, before any rewrite.
    const draft = draftOf(
      "# proxy for the office network\nDEEPSEEK_API_KEY=sk-1\n\nNEW_PROXY"
    )
    const agent = makeAgent({
      agent_type: "deepseek" as AgentType,
      env: { DEEPSEEK_API_KEY: "sk-1" },
    })
    expect(rebaseDeepSeekDraft(draft, agent)).toBe(draft)
  })
})

describe("important env keys", () => {
  // Qoder is the only agent with an EMPTY slot (it talks solely to its own
  // service, so there is no endpoint variable). `keys.apiBaseUrl[0]` is then
  // `undefined`, and the writer used to hand that straight to `patchEnvText` —
  // producing an env line literally named `undefined` and silently swallowing
  // the value the user typed.
  it("never writes an `undefined` key for a slot the agent has no var for", () => {
    expect(importantEnvKeysByAgent("qoder" as AgentType).apiBaseUrl).toEqual([])
    const before = "QODER_MODEL=qmodel_38max"
    const after = patchEnvByImportantKey(
      "qoder" as AgentType,
      before,
      "apiBaseUrl",
      "https://example.com"
    )
    expect(after).toBe(before)
    expect(after).not.toContain("undefined")
  })

  // …and the field is hidden, so the no-op above is unreachable in practice
  // rather than a silently-ignored input the user can type into.
  it("hides only the fields whose slot is empty", () => {
    expect(importantFieldsFor("qoder" as AgentType)).toEqual({
      apiBaseUrl: false,
      apiKey: true,
      model: true,
    })
    expect(importantFieldsFor("deepseek" as AgentType)).toEqual({
      apiBaseUrl: true,
      apiKey: true,
      model: true,
    })
    // The generic fallback keeps all three for agents with no special-casing.
    expect(importantFieldsFor("open_code" as AgentType)).toEqual({
      apiBaseUrl: true,
      apiKey: true,
      model: true,
    })
  })

  // The credential Qoder actually reads. Generic OPENAI_*/API_KEY aliases must
  // stay out: Qoder reads neither, so listing them would let the auth panel
  // report "configured" off a key that never reaches the agent.
  it("writes Qoder's PAT and model to the vars the CLI documents", () => {
    const keys = importantEnvKeysByAgent("qoder" as AgentType)
    expect(keys.apiKey).toEqual(["QODER_PERSONAL_ACCESS_TOKEN"])
    expect(keys.model).toEqual(["QODER_MODEL"])

    const withPat = patchEnvByImportantKey(
      "qoder" as AgentType,
      "",
      "apiKey",
      "pat-123"
    )
    expect(withPat).toBe("QODER_PERSONAL_ACCESS_TOKEN=pat-123")
    expect(
      patchEnvByImportantKey(
        "qoder" as AgentType,
        withPat,
        "model",
        "qmodel_38max"
      )
    ).toContain("QODER_MODEL=qmodel_38max")
  })
})

describe("Kiro env keys", () => {
  // KIRO_API_KEY is the only env Kiro CLI reads for sign-in; there is no
  // endpoint or model variable, so only the key field is offered.
  it("offers only the API key, under the name Kiro reads", () => {
    expect(importantEnvKeysByAgent("kiro" as AgentType)).toEqual({
      apiBaseUrl: [],
      apiKey: ["KIRO_API_KEY"],
      model: [],
    })
    expect(importantFieldsFor("kiro" as AgentType)).toEqual({
      apiBaseUrl: false,
      apiKey: true,
      model: false,
    })
    expect(
      patchEnvByImportantKey("kiro" as AgentType, "", "apiKey", "ksk_1")
    ).toBe("KIRO_API_KEY=ksk_1")
  })
})

describe("TRAE CLI env keys", () => {
  // TRAE CLI's sign-in for a browser-less machine is its personal access
  // token, and `TRAECLI_HOST` points it at an enterprise's own deployment;
  // the model is chosen over ACP, so there is no model variable.
  it("offers the token and the API URL under the names TRAE CLI reads", () => {
    expect(importantEnvKeysByAgent("trae" as AgentType)).toEqual({
      apiBaseUrl: ["TRAECLI_HOST"],
      apiKey: ["TRAECLI_PERSONAL_ACCESS_TOKEN"],
      model: [],
    })
    expect(importantFieldsFor("trae" as AgentType)).toEqual({
      apiBaseUrl: true,
      apiKey: true,
      model: false,
    })
    expect(
      patchEnvByImportantKey("trae" as AgentType, "", "apiKey", "pat_1")
    ).toBe("TRAECLI_PERSONAL_ACCESS_TOKEN=pat_1")
  })
})

describe("Command Code env keys", () => {
  // Command Code's sign-in for a browser-less machine is the API key it reads
  // ahead of its stored login; providers of the user's own (BYOK) are
  // connected inside Command Code (`/connect`) and the model is chosen over
  // ACP, so there is no endpoint or model variable.
  it("offers only the API key, under the name Command Code reads", () => {
    expect(importantEnvKeysByAgent("command_code" as AgentType)).toEqual({
      apiBaseUrl: [],
      apiKey: ["COMMAND_CODE_API_KEY"],
      model: [],
    })
    expect(importantFieldsFor("command_code" as AgentType)).toEqual({
      apiBaseUrl: false,
      apiKey: true,
      model: false,
    })
    expect(
      patchEnvByImportantKey("command_code" as AgentType, "", "apiKey", "k_1")
    ).toBe("COMMAND_CODE_API_KEY=k_1")
  })
})

describe("codex ACP preset disclosures", () => {
  // Every claim the panel makes about the seeded approval preset is only true
  // when a preset is actually seeded. `default_permissions` shadowing means
  // `codex_initial_agent_mode` declines to map the config at all, so the
  // session falls back to the adapter's `agent` default — whose approvals are
  // pre-screened by a model, not routed to the user.
  it("stops claiming a seeded preset once default_permissions shadows the keys", () => {
    expect(codexSandboxSeedsAcpPreset(false)).toBe(true)
    expect(codexSandboxSeedsAcpPreset(true)).toBe(false)
  })

  it("only notes the 1.7–1.13 read-only gap when codeg really seeds read-only", () => {
    // Unshadowed read-only: codeg injects the `read-only` preset, which on
    // codex-acp 1.7.0–1.13.x is workspace-write with `approvalsReviewer:
    // "user"` (2.0.0 made it read-only again). Both halves of the note hold.
    expect(showsCodexReadOnlyAcpWarning("read-only", false)).toBe(true)
    // Shadowed: no preset is injected, so the warning's promise that every
    // escalation reaches the user would be false — and it would sit directly
    // under `sandboxShadowedWarning` saying the key is ignored.
    expect(showsCodexReadOnlyAcpWarning("read-only", true)).toBe(false)
    // Other sandbox modes never select the read-only preset ("" = unset).
    for (const mode of ["workspace-write", "danger-full-access", ""] as const) {
      expect(showsCodexReadOnlyAcpWarning(mode, false)).toBe(false)
      expect(showsCodexReadOnlyAcpWarning(mode, true)).toBe(false)
    }
  })
})

describe("ZCode runtime configuration", () => {
  it("keeps provider credentials in the official runtime", () => {
    expect(importantFieldsFor("zcode")).toEqual({
      apiBaseUrl: false,
      apiKey: false,
      model: false,
    })
    const env =
      "ZCODE_BIN=C:/My ZCode/zcode.cjs\nZCODE_NODE=C:/My Node/node.exe"
    expect(patchEnvByImportantKey("zcode", env, "apiKey", "unused")).toBe(env)
  })

  it("explains that the official CLI is required even when the adapter is installed", () => {
    const adapter: AdapterInfo = {
      adapter_package: "zcode-acp-server@0.69.2",
      adapter_cmd: "zcode-acp-server",
      adapter_installed: true,
      native_cmd: "zcode",
      native_label: "ZCode CLI",
      native_path: null,
      native_required: true,
      shared_config_dir: "~/.zcode",
      docs_url: "https://github.com/william0wang/zcode-acp",
    }
    const check = buildAcpAdapterCheck(adapter)
    expect(check?.status).toBe("warn")
    expect(check?.message).toContain("Install and sign in")
    expect(check?.message).not.toContain("not required")
    expect(
      buildAcpAdapterCheck({ ...adapter, native_path: "C:/ZCode/zcode.cjs" })
        ?.status
    ).toBe("pass")
  })
})

describe("MiniMax Code native configuration", () => {
  it("does not offer generic API fields or write keys to codeg settings", () => {
    expect(importantEnvKeysByAgent("minimax_code")).toEqual({
      apiBaseUrl: [],
      apiKey: [],
      model: [],
    })
    expect(importantFieldsFor("minimax_code")).toEqual({
      apiBaseUrl: false,
      apiKey: false,
      model: false,
    })
    expect(
      patchEnvByImportantKey("minimax_code", "KEEP=value", "apiKey", "secret")
    ).toBe("KEEP=value")
  })
})

describe("Oh My Pi native configuration", () => {
  it("does not offer generic API fields or write keys to codeg settings", () => {
    expect(importantEnvKeysByAgent("oh_my_pi")).toEqual({
      apiBaseUrl: [],
      apiKey: [],
      model: [],
    })
    expect(importantFieldsFor("oh_my_pi")).toEqual({
      apiBaseUrl: false,
      apiKey: false,
      model: false,
    })
    expect(
      patchEnvByImportantKey("oh_my_pi", "KEEP=value", "apiKey", "secret")
    ).toBe("KEEP=value")
  })
})
