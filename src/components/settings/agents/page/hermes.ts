// Hermes: what Codeg shows of its .env and config.yaml.

import {
  HERMES_PROVIDERS,
  type HermesLocalConfig,
  type HermesProviderOption,
} from "@/lib/types"

import { parseConfigJsonText } from "./config-json"

export interface HermesConfig {
  provider: string
  model: string
  baseUrl: string
  /** Shown masked. */
  apiKey: string
  hermesHome: string
  setupCommand: string
  modelCommand: string
}

/** The projection of ~/.hermes/.env and config.yaml in `config_json`, with the
 *  provider a fresh setup starts on. */
export function hermesConfigOf(configText: string | null): HermesConfig {
  const config = parseConfigJsonText(configText ?? "")
    .config as HermesLocalConfig
  return {
    provider: config.provider ?? "openrouter",
    model: config.model ?? "",
    baseUrl: config.baseUrl ?? "",
    apiKey: config.apiKey ?? "",
    hermesHome: config.hermesHome ?? "",
    setupCommand: config.setupCommand ?? "",
    modelCommand: config.modelCommand ?? "",
  }
}

export function hermesProvider(id: string): HermesProviderOption | null {
  return HERMES_PROVIDERS.find((provider) => provider.id === id) ?? null
}

/** `configText` with what was stored, until Hermes' files are read again. */
export function withHermesConfig(
  configText: string | null,
  stored: Partial<HermesLocalConfig>
): string {
  return JSON.stringify({
    ...parseConfigJsonText(configText ?? "").config,
    ...stored,
  })
}
