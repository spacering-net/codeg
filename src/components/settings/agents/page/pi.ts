// Pi: the provider, model and thinking level its own files name
// (settings.json, auth.json, models.json).

import type { acpUpdatePiConfig, loadPiConfig } from "@/lib/api"
import { PI_CONFIG_DIR_ENV } from "@/lib/pi-config"
import {
  reasoningFromModel,
  reasoningToMap,
  type PiModelReasoning,
  type PiThinkingLevel,
} from "@/lib/pi-thinking"
import type { ProviderModelsProtocol } from "@/lib/types"

/** Where Pi keeps its settings and its sessions, when not in its own folder. */
export const PI_FOLDERS = {
  config: PI_CONFIG_DIR_ENV,
  sessions: "PI_CODING_AGENT_SESSION_DIR",
} as const

/** Whether Pi would look for the folder in whatever folder it is started in. */
export function isRelativePiFolder(text: string): boolean {
  const path = text.trim()
  return path !== "" && !/^(~($|[\\/])|\/|\\\\|[A-Za-z]:[\\/])/.test(path)
}

export type PiConfig = Awaited<ReturnType<typeof loadPiConfig>>

/** The protocols Pi speaks with a provider of the user's own. */
export const PI_CUSTOM_API_PROTOCOLS = [
  "openai-completions",
  "openai-responses",
  "anthropic-messages",
  "google-generative-ai",
] as const

/** How a provider of the user's own that speaks `api` lists its models. */
export function piModelsProtocol(api: string): ProviderModelsProtocol {
  if (api === "anthropic-messages") return "anthropic"
  if (api === "google-generative-ai") return "gemini"
  return "openai"
}

/** A model that never declared reasoning: Pi runs it with thinking off. */
const NO_REASONING: PiModelReasoning = {
  enabled: false,
  levels: [],
  wireValues: {},
}

export interface PiDraft {
  /** Whether the provider is one of the user's own, in models.json. */
  custom: boolean
  provider: string
  baseUrl: string
  api: string
  model: string
  /** The own provider's models as edited; `null` leaves the file's list. */
  models: string[] | null
  reasoning: PiModelReasoning
  thinkingLevel: string
  /** Empty keeps the stored one. */
  apiKey: string
}

function storedProvider(config: PiConfig, id: string) {
  return config.customProviders.find((provider) => provider.id === id)
}

/** The ids of the models the file lists for an own provider. */
export function piStoredModels(config: PiConfig, provider: string): string[] {
  return (
    storedProvider(config, provider.trim())?.models?.map(({ id }) => id) ?? []
  )
}

function reasoningOf(config: PiConfig, draft: PiDraft): PiModelReasoning {
  if (!draft.custom) return NO_REASONING
  const model = storedProvider(config, draft.provider.trim())?.models?.find(
    ({ id }) => id === draft.model.trim()
  )
  return reasoningFromModel(model?.reasoning, model?.thinkingLevelMap)
}

export function piDraftOf(config: PiConfig): PiDraft {
  const provider = config.defaultProvider ?? ""
  const own = storedProvider(config, provider)
  const draft: PiDraft = {
    custom: own !== undefined,
    provider,
    baseUrl: own?.baseUrl ?? "",
    api: own?.api || PI_CUSTOM_API_PROTOCOLS[0],
    model: config.defaultModel ?? "",
    models: null,
    reasoning: NO_REASONING,
    thinkingLevel: config.defaultThinkingLevel ?? "",
    apiKey: "",
  }
  return { ...draft, reasoning: reasoningOf(config, draft) }
}

/**
 * The form after an edit. The list of models belongs to one provider, and what
 * a model says about reasoning to that model: with another one named, the form
 * shows what the file has for it, so a save never wipes a declaration written
 * there by hand.
 */
export function piDraftWith(
  config: PiConfig,
  draft: PiDraft,
  patch: Partial<PiDraft>
): PiDraft {
  const next = { ...draft, ...patch }
  const otherProvider =
    next.custom !== draft.custom ||
    next.provider.trim() !== draft.provider.trim()
  if (otherProvider) next.models = null
  if (otherProvider || next.model.trim() !== draft.model.trim()) {
    next.reasoning = reasoningOf(config, next)
  }
  return next
}

/** Another provider picked: `null` is one of the user's own, which starts from
 *  the first one the file has. */
export function piDraftWithProvider(
  config: PiConfig,
  draft: PiDraft,
  provider: string | null
): PiDraft {
  if (provider !== null) {
    return piDraftWith(config, draft, { custom: false, provider })
  }
  const first = config.customProviders[0]
  return piDraftWith(config, draft, {
    custom: true,
    provider: first?.id ?? "",
    baseUrl: first?.baseUrl ?? "",
    api: first?.api || PI_CUSTOM_API_PROTOCOLS[0],
  })
}

/** A level the own provider's model doesn't declare: Pi would lower it. */
export function piLevelUnlisted(draft: PiDraft): boolean {
  return (
    draft.custom &&
    draft.reasoning.enabled &&
    draft.thinkingLevel !== "" &&
    !draft.reasoning.levels.includes(draft.thinkingLevel as PiThinkingLevel)
  )
}

/** Why the form can't be stored: the text's key under
 *  `AcpAgentSettings.pi`. */
export function piProblem(
  draft: PiDraft
):
  | "providerModelRequired"
  | "baseUrlRequired"
  | "levelsEmptyError"
  | "defaultLevelUnlisted"
  | null {
  if (!draft.provider.trim() || !draft.model.trim()) {
    return "providerModelRequired"
  }
  if (!draft.custom) return null
  if (!draft.baseUrl.trim()) return "baseUrlRequired"
  // Nothing ticked leaves the model without a single level but "off", which is
  // what declaring reasoning is meant to change.
  if (draft.reasoning.enabled && draft.reasoning.levels.length === 0) {
    return "levelsEmptyError"
  }
  return piLevelUnlisted(draft) ? "defaultLevelUnlisted" : null
}

/** The level that is stored: a model without reasoning has only "off". */
export function piThinkingLevelOf(draft: PiDraft): string {
  return draft.custom && !draft.reasoning.enabled ? "off" : draft.thinkingLevel
}

export function piUpdateOf(
  draft: PiDraft
): Parameters<typeof acpUpdatePiConfig>[0] {
  const base = {
    provider: draft.provider.trim(),
    model: draft.model.trim(),
    thinkingLevel: piThinkingLevelOf(draft) || undefined,
    apiKey: draft.apiKey.trim() || undefined,
  }
  if (!draft.custom) return base
  return {
    ...base,
    customBaseUrl: draft.baseUrl.trim(),
    customApi: draft.api,
    modelReasoning: {
      reasoning: draft.reasoning.enabled,
      thinkingLevelMap: reasoningToMap(draft.reasoning) as Record<
        string,
        string | null
      >,
    },
    customModels: draft.models ?? undefined,
  }
}
