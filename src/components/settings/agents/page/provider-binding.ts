// Model provider binding: bound provider, binding model, rebind target.

import type { ProviderBindingArgs } from "@/lib/api"
import type {
  AcpAgentInfo,
  AgentType,
  ModelProviderInfo,
  ProviderProtocol,
} from "@/lib/types"
import {
  parseClaudeProviderModel,
  serializeClaudeProviderModel,
  serializeCodexModelConfig,
  type ClaudeProviderModel,
} from "@/lib/types"
import { effectiveProtocol, endpointUrl } from "@/lib/provider-binding"
import { withAntigravityDefaultModel } from "@/components/settings/antigravity-model-levels"

import type { AgentDraft } from "./agent-draft"
import { parseEnvText } from "./env"
import {
  importantEnvKeysByAgent,
  patchImportantConfigText,
} from "./important-fields"
import { parseConfigJsonText } from "./config-json"

/** A bound provider as one agent sees it: the provider's URL for the format
 *  the binding talks, its key, and the agent's own model value for it. */
export interface BoundProviderView {
  api_url: string
  api_key: string
  model: string | null
}

export function boundProviderView(
  agentType: AgentType,
  provider: ModelProviderInfo | null | undefined,
  protocol: ProviderProtocol | null | undefined,
  model: string | null
): BoundProviderView | undefined {
  if (!provider) return undefined
  return {
    api_url:
      endpointUrl(provider, effectiveProtocol(agentType, provider, protocol)) ??
      "",
    api_key: provider.api_key,
    model,
  }
}

/** The model value a draft holds for its bound provider, in the agent's own
 *  format: Claude Code's slot JSON, Codex's model config, else a model id. */
export function bindingModelOf(
  agentType: AgentType,
  draft: Pick<
    AgentDraft,
    | "model"
    | "claudeMainModel"
    | "claudeReasoningModel"
    | "claudeDefaultHaikuModel"
    | "claudeDefaultSonnetModel"
    | "claudeDefaultOpusModel"
    | "claudeDefaultFableModel"
    | "claudeCustomModelOption"
    | "claudeCustomModelOptionName"
    | "claudeCustomModelOptionDescription"
    | "providerPickerModels"
    | "codexModelList"
    | "envText"
    | "antigravityBindingModel"
  >
): string | null {
  if (agentType === "claude_code") {
    return serializeClaudeProviderModel({
      main: draft.claudeMainModel,
      reasoning: draft.claudeReasoningModel,
      haiku: draft.claudeDefaultHaikuModel,
      sonnet: draft.claudeDefaultSonnetModel,
      opus: draft.claudeDefaultOpusModel,
      fable: draft.claudeDefaultFableModel,
      customOption: draft.claudeCustomModelOption,
      customOptionName: draft.claudeCustomModelOptionName,
      customOptionDescription: draft.claudeCustomModelOptionDescription,
      pickerModels: draft.providerPickerModels,
    })
  }
  if (agentType === "codex") {
    // A built-in model picked as the default is a deviation the binding has
    // to carry too, or the save would clear codex's root `model`.
    const serialized = serializeCodexModelConfig(draft.codexModelList)
    const fallback = draft.codexModelList.default?.trim()
    return (
      serialized ??
      (fallback ? JSON.stringify({ customs: [], default: fallback }) : null)
    )
  }
  // Antigravity's levels as stored, with the raw editor's default model —
  // a line deleted there is cleared, not restored from a stale field.
  if (agentType === "antigravity") {
    const defaultModel = parseEnvText(draft.envText).AGY_ACP_DEFAULT_MODEL
    return withAntigravityDefaultModel(
      draft.antigravityBindingModel,
      defaultModel?.trim() || null
    )
  }
  // A single model id, as the env the save sends names it: the raw editor
  // can change it without the structured field knowing. DeepSeek's and
  // Antigravity's launch model is the raw editor's alone: a line deleted
  // there is cleared, not restored from the draft's stale field.
  // Only the agent's own key (the first): the backend writes the binding to
  // it, while a generic alias such as `MODEL` is not this binding's.
  const env = parseEnvText(draft.envText)
  const modelKey = importantEnvKeysByAgent(agentType).model[0]
  if (modelKey && modelKey in env) return env[modelKey].trim() || null
  if (agentType === "deepseek") return null
  return draft.model.trim() || null
}

/** A Claude binding's model value as the draft's model fields. */
export function claudeSlotsOf(model: ClaudeProviderModel) {
  return {
    claudeMainModel: model.main ?? "",
    claudeReasoningModel: model.reasoning ?? "",
    claudeDefaultHaikuModel: model.haiku ?? "",
    claudeDefaultSonnetModel: model.sonnet ?? "",
    claudeDefaultOpusModel: model.opus ?? "",
    claudeDefaultFableModel: model.fable ?? "",
    claudeCustomModelOption: model.customOption ?? "",
    claudeCustomModelOptionName: model.customOptionName ?? "",
    claudeCustomModelOptionDescription: model.customOptionDescription ?? "",
  }
}

/** The binding an agent has saved, to keep as it is on a save that does
 *  not edit it. */
export function savedBindingOf(
  agent: Pick<
    AcpAgentInfo,
    "model_provider_id" | "model_provider_protocol" | "model_provider_model"
  >
): ProviderBindingArgs | null {
  if (agent.model_provider_id == null) return null
  return {
    modelProviderId: agent.model_provider_id,
    modelProviderProtocol: agent.model_provider_protocol ?? null,
    modelProviderModel: agent.model_provider_model ?? null,
  }
}

/** The binding a draft asks for, or null for none. */
export function providerBindingOf(
  agentType: AgentType,
  draft: Parameters<typeof bindingModelOf>[1] &
    Pick<AgentDraft, "modelProviderId" | "modelProviderProtocol">
): ProviderBindingArgs | null {
  if (draft.modelProviderId == null) return null
  return {
    modelProviderId: draft.modelProviderId,
    modelProviderProtocol: draft.modelProviderProtocol,
    modelProviderModel: bindingModelOf(agentType, draft),
  }
}

/**
 * Make a Claude agent's native config provider-authoritative. When a provider
 * was bound in an earlier session, the on-disk config loaded into the draft can
 * still carry stale model keys (e.g. a leftover ANTHROPIC_CUSTOM_MODEL_OPTION)
 * that no longer match the provider — `handleModelProviderSelect` only rewrites
 * configText when the dropdown changes, not on reload. A config-management save
 * would otherwise persist that stale text back over the backend bind cascade, so
 * re-derive the provider-controlled keys here (empty => cleared by `assignEnv`)
 * before saving. Unrelated config/env keys are preserved.
 */
export function applyClaudeProviderToConfigText(
  configText: string,
  provider: BoundProviderView
): string {
  const model = parseClaudeProviderModel(provider.model ?? null)
  return patchImportantConfigText("claude_code", configText, {
    apiBaseUrl: provider.api_url,
    apiKey: provider.api_key,
    claudeMainModel: model.main ?? "",
    claudeReasoningModel: model.reasoning ?? "",
    claudeDefaultHaikuModel: model.haiku ?? "",
    claudeDefaultSonnetModel: model.sonnet ?? "",
    claudeDefaultOpusModel: model.opus ?? "",
    claudeDefaultFableModel: model.fable ?? "",
    claudeCustomModelOption: model.customOption ?? "",
    claudeCustomModelOptionName: model.customOptionName ?? "",
    claudeCustomModelOptionDescription: model.customOptionDescription ?? "",
  }).configText
}

/**
 * Decide the config text to persist for a config-management save. For a bound
 * Claude agent with VALID config JSON, rewrite the provider-controlled keys to be
 * provider-authoritative (see {@link applyClaudeProviderToConfigText}). Anything
 * else — non-Claude, unbound, or INVALID JSON — passes through unchanged. The
 * invalid-JSON passthrough is important: persistConfig must still surface the
 * parse error, otherwise patchImportantConfigText would silently recover the bad
 * text as `{}` and persist provider-derived config over the user's broken edits.
 */
export function configTextForClaudeSave(
  configText: string,
  agentType: AgentType,
  modelProviderId: number | null,
  provider: BoundProviderView | undefined
): string {
  if (
    agentType === "claude_code" &&
    modelProviderId != null &&
    provider &&
    !parseConfigJsonText(configText).error
  ) {
    return applyClaudeProviderToConfigText(configText, provider)
  }
  return configText
}

/**
 * Which provider an agent should land on when it returns to "model_provider"
 * auth mode with no binding in the draft.
 *
 * In order: `lastPick`, the user's own last pick for this agent in this panel;
 * `savedBinding`, the provider the agent is bound to on disk; then the head of
 * the list. Each candidate counts only while it is still listed (not deleted,
 * not moved to another agent), so a stale pick falls through to a saved
 * binding that is still good rather than straight to the head. Going straight
 * to `available[0]` rebound the agent to its OLDEST provider (the list arrives
 * ordered by row id) whenever the auth-mode dropdown round-tripped through
 * another mode, and the rebind copies that provider's model names into the
 * draft, the env text and the config text. The head stays the fallback for a
 * first-time pick.
 */
export function providerToRebindTo(
  available: readonly ModelProviderInfo[],
  lastPick: number | null | undefined,
  savedBinding: number | null | undefined
): ModelProviderInfo | null {
  const listed = (id: number | null | undefined) =>
    id == null ? undefined : available.find((provider) => provider.id === id)
  return listed(lastPick) ?? listed(savedBinding) ?? available[0] ?? null
}
