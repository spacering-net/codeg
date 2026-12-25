// The per-agent draft the agents settings page edits.

import type {
  AgentType,
  CodexGranularApproval,
  ProviderProtocol,
  CodexModelConfig,
} from "@/lib/types"

import type { ClaudeAuthMode } from "./claude"
import type { GeminiAuthMode } from "./gemini"
import type { ClineProvider } from "./cline"
import type { GrokAuthMethod } from "./grok"
import type { CodexAuthMode } from "./codex"
import type {
  CodexApprovalPolicyChoice,
  CodexSandboxModeChoice,
  CodexSandboxBaseline,
} from "./codex-sandbox"

export interface AgentDraft {
  enabled: boolean
  envText: string
  systemInstructionsText: string
  /** The instructions file's content when the draft was built (or last
   *  saved): the shared save sends the text only when it differs, so an
   *  untouched draft never writes the agent's file. */
  systemInstructionsBaseline: string
  configText: string
  apiBaseUrl: string
  apiKey: string
  model: string
  claudeAuthMode: ClaudeAuthMode
  modelProviderId: number | null
  /** The format the bound provider is talked to in; null picks the agent's
   *  first one the provider serves. */
  modelProviderProtocol: ProviderProtocol | null
  /** Claude Code's /model picker ids for the bound provider — part of the
   *  binding's model value, apart from the unbound panel's
   *  `claudePickerModels`. */
  providerPickerModels: string[]
  /** Antigravity's binding model value as stored: the gateway's models and
   *  their reasoning levels, kept by a save that does not edit them. */
  antigravityBindingModel: string | null
  geminiAuthMode: GeminiAuthMode
  geminiApiKey: string
  googleApiKey: string
  googleCloudProject: string
  googleCloudLocation: string
  googleApplicationCredentials: string
  codexAuthMode: CodexAuthMode
  codexModelProvider: string
  codexProviderOptions: string[]
  /** `[model_providers.<active>].supports_websockets` — see
   * {@link codexWebsocketSwitchApplies}. */
  codexSupportsWebsockets: boolean
  /** `[features].default_mode_request_user_input` — see
   * {@link CODEX_DEFAULT_MODE_REQUEST_USER_INPUT_KEY}. */
  codexDefaultModeRequestUserInput: boolean
  /** Root `suppress_unstable_features_warning` — see
   * {@link CODEX_SUPPRESS_UNSTABLE_FEATURES_WARNING_KEY}. */
  codexSuppressUnstableFeaturesWarning: boolean
  /** Sandbox / approval group — the thread defaults codex applies to turns it
   * starts itself (`/goal`, `/review`, `/compact`). Held as plain draft state
   * (not derived from `codexConfigTomlText`) and merged into config.toml
   * server-side on save. */
  codexApprovalPolicy: CodexApprovalPolicyChoice
  codexGranular: CodexGranularApproval
  codexSandboxMode: CodexSandboxModeChoice
  /** `writable_roots`, one absolute path per line. */
  codexWritableRootsText: string
  codexNetworkAccess: boolean
  codexExcludeTmpdirEnvVar: boolean
  codexExcludeSlashTmp: boolean
  /** The sandbox group as it was read off disk. A save sends only the fields
   * that differ from this, so neither the raw config.toml editor nor an
   * untouched control can revert the other. */
  codexSandboxBaseline: CodexSandboxBaseline
  /** Read-only diagnostics from the backend projection: `default_permissions`
   * makes codex ignore `sandbox_mode` entirely. */
  codexSandboxShadowed: boolean
  codexSandboxHasPermissionsTable: boolean
  claudeMainModel: string
  claudeReasoningModel: string
  claudeDefaultHaikuModel: string
  claudeDefaultSonnetModel: string
  claudeDefaultOpusModel: string
  claudeDefaultFableModel: string
  claudeCustomModelOption: string
  claudeCustomModelOptionName: string
  claudeCustomModelOptionDescription: string
  // Claude Code hardening toggles (native config `env`). `claudeSendAttributionHeader`
  // → CLAUDE_CODE_ATTRIBUTION_HEADER (on="1"/off="0"), default off (don't send).
  // `claudeDisableNonessentialTraffic` → CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC,
  // default on (disabled).
  claudeSendAttributionHeader: boolean
  claudeDisableNonessentialTraffic: boolean
  /** CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY: Claude lists the gateway's
   *  own Claude models. Any non-empty value turns it on, so off removes it. */
  claudeGatewayDiscovery: boolean
  /** The /model picker ids codeg adds while no provider is bound, and as
   *  loaded: a save stores them only once they moved off it. */
  claudePickerModels: string[]
  claudePickerModelsBaseline: string[]
  codexAuthJsonText: string
  codexConfigTomlText: string
  /** The config.toml text the draft was loaded from. Sent with a save, so the
   *  backend can tell a hand edit of a key it manages (`model_catalog_json`,
   *  root `model` while a catalog is published) from the disk changing. */
  codexConfigTomlBaseline: string
  /** Structured codex model list (mirrors the catalog source sidecar). The
   *  backend publishes the catalog, `model_catalog_json` and root `model` from
   *  it on save. */
  codexModelList: CodexModelConfig
  grokConfigTomlText: string
  // Grok authentication method (subscription via `grok login` vs XAI_API_KEY).
  // Recorded in env as GROK_AUTH_MODE; drives which credential body renders and
  // whether XAI_API_KEY is stripped from env on subscription.
  grokAuthMode: GrokAuthMethod
  // Grok structured controls (empty string = "unset / use default"). Backed by
  // ~/.grok/config.toml [ui].permission_mode / [models].default_reasoning_effort;
  // merged onto the current on-disk config server-side on save.
  grokPermissionMode: string
  grokReasoningEffort: string
  // Grok custom model (BYO endpoint) → [model.<id>] + [models].default. Numeric
  // fields are held as strings for their inputs and parsed on save.
  grokCustomModelId: string
  grokCustomBaseUrl: string
  grokCustomApiKey: string
  grokCustomApiBackend: string
  grokCustomContextWindow: string
  // [model.<id>].reasoning_efforts levels (see toggleGrokReasoningEffort for
  // how the chips edit them), and the list as read when the draft was built:
  // the levels are sent only once the chips moved off it.
  grokCustomReasoningEfforts: string[]
  grokCustomReasoningEffortsBaseline: string[]
  /** The endpoint's other models codeg offers beside the managed one, and the
   *  list as read: sent only once it moved off it. */
  grokCustomExtraModels: string[]
  grokCustomExtraModelsBaseline: string[]
  grokAutoCompactThreshold: string
  openClawGatewayUrl: string
  openClawGatewayToken: string
  openClawSessionKey: string
  clineProvider: ClineProvider
  clineApiKey: string
  clineModel: string
  clineBaseUrl: string
  /** The ids of an OpenAI-compatible provider's `models.json` table: the only
   *  models a Cline session can pick for it. `null` while the config names no
   *  table, so a save leaves the one on disk as it is. */
  clineModels: string[] | null
  // Hermes — `apiKey`/`model`/`apiBaseUrl` are reused for the active provider's
  // key, model.default, and model.base_url. These carry the rest.
  hermesProvider: string
  hermesConfigYaml: string
  hermesHome: string
  hermesSetupCommand: string
  hermesModelCommand: string
}

/** Every agent's draft beside what is saved of it. */
export interface DraftState {
  drafts: Partial<Record<AgentType, AgentDraft>>
  /** What the agent's settings hold: the draft as built from them, moved on
   *  by each save. */
  saved: Partial<Record<AgentType, AgentDraft>>
}

/** Bookkeeping, not an edit: the values a draft was read with (sent along
 *  with a save) and the instructions text (held against its own baseline). */
function bookkeeping(key: string): boolean {
  return key.endsWith("Baseline") || key === "systemInstructionsText"
}

function sameValue(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) {
      return false
    }
    return a.every((item, index) => sameValue(item, b[index]))
  }
  if (
    typeof a !== "object" ||
    typeof b !== "object" ||
    a === null ||
    b === null
  ) {
    return false
  }
  const left = a as Record<string, unknown>
  const right = b as Record<string, unknown>
  const keys = new Set([...Object.keys(left), ...Object.keys(right)])
  for (const key of keys) {
    if (!sameValue(left[key], right[key])) return false
  }
  return true
}

/**
 * The draft holds changes its saved copy doesn't: a field moved off it, or
 * the instructions text off what the file holds. A draft without a saved
 * copy is compared on its instructions only.
 */
export function draftChanged(draft: AgentDraft, saved?: AgentDraft): boolean {
  if (draft.systemInstructionsText !== draft.systemInstructionsBaseline) {
    return true
  }
  if (!saved || draft === saved) return false
  const current = draft as unknown as Record<string, unknown>
  const stored = saved as unknown as Record<string, unknown>
  for (const key of Object.keys(current)) {
    if (bookkeeping(key)) continue
    if (!sameValue(current[key], stored[key])) return true
  }
  return false
}

/**
 * The draft put back to what is saved. It keeps its own baselines (the
 * values it was last read with), and its instructions text goes back to what
 * the file holds.
 */
export function discardDraft(
  draft: AgentDraft,
  saved?: AgentDraft
): AgentDraft {
  const restored: AgentDraft = saved ? { ...saved } : { ...draft }
  const target = restored as unknown as Record<string, unknown>
  const own = draft as unknown as Record<string, unknown>
  for (const key of Object.keys(own)) {
    if (key.endsWith("Baseline")) target[key] = own[key]
  }
  restored.systemInstructionsText = draft.systemInstructionsBaseline
  return restored
}
