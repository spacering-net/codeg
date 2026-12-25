// OpenCode config view, npm options and config patches.

import {
  isProviderEnabled,
  readMainModel,
  readProviderBlocks,
  readSmallModel,
  type OpenCodeProviderBlock,
} from "@/lib/opencode-connect"
import { parseJsoncObject, patchJsoncText } from "@/lib/jsonc-edit"
import { toErrorMessage } from "@/lib/app-error"

import { asObjectRecord } from "./config-json"

interface OpenCodeProviderView extends OpenCodeProviderBlock {
  modelCount: number
  /** Whether this config lets OpenCode use the provider (`policies`). */
  enabled: boolean
}

interface OpenCodeConfigView {
  model: string
  smallModel: string
  providerIds: string[]
  providers: Record<string, OpenCodeProviderView>
}

export const OPENCODE_PROVIDER_NPM_OPTIONS = [
  {
    value: "@ai-sdk/openai-compatible",
    label: "@ai-sdk/openai-compatible",
  },
  {
    value: "@ai-sdk/cerebras",
    label: "@ai-sdk/cerebras",
  },
  {
    value: "@ai-sdk/azure",
    label: "@ai-sdk/azure",
  },
  {
    value: "@ai-sdk/xai",
    label: "@ai-sdk/xai",
  },
  {
    value: "@ai-sdk/anthropic",
    label: "@ai-sdk/anthropic",
  },
  {
    value: "@ai-sdk/amazon-bedrock",
    label: "@ai-sdk/amazon-bedrock",
  },
  {
    value: "@ai-sdk/google",
    label: "@ai-sdk/google",
  },
  {
    value: "@ai-sdk/google-vertex",
    label: "@ai-sdk/google-vertex",
  },
  {
    value: "@ai-sdk/deepseek",
    label: "@ai-sdk/deepseek",
  },
] as const

export function buildOpenCodeNpmOptions(currentValue: string): string[] {
  const next = new Set<string>(
    OPENCODE_PROVIDER_NPM_OPTIONS.map((v) => v.value)
  )
  const current = currentValue.trim()
  if (current) next.add(current)
  return Array.from(next)
}

/** The OpenCode config as the panel shows it. The file may hold comments and
 *  1.x-shaped provider blocks; see `src/lib/opencode-connect.ts`. A document
 *  that does not parse reads as empty — the structured editors then refuse to
 *  write (see `patchOpenCodeConfigText`). */
export function extractOpenCodeConfigValues(
  configText: string
): OpenCodeConfigView {
  const config = parseJsoncObject(configText).value ?? {}
  const blocks = readProviderBlocks(config)
  const providerIds = Object.keys(blocks)
  const providers: Record<string, OpenCodeProviderView> = {}
  for (const id of providerIds) {
    providers[id] = {
      ...blocks[id],
      modelCount: blocks[id].modelIds.length,
      enabled: isProviderEnabled(config, id),
    }
  }
  return {
    model: readMainModel(config),
    smallModel: readSmallModel(config),
    providerIds,
    providers,
  }
}

/** The models of an existing OpenCode provider block (either shape), or null
 *  when the config declares no such block or it lists no models. */
export function existingBlockModels(
  config: Record<string, unknown>,
  providerId: string
): Record<string, unknown> | null {
  const native = asObjectRecord(asObjectRecord(config.providers)?.[providerId])
  const block =
    native ?? asObjectRecord(asObjectRecord(config.provider)?.[providerId])
  return block ? asObjectRecord(block.models) : null
}

/**
 * Apply a structured change to OpenCode's config text, keeping the user's
 * comments and formatting outside the changed keys. Text that does not parse
 * is never replaced: the change is refused with the parse error, for the raw
 * editor to fix.
 */
export function patchOpenCodeConfigText(
  configText: string,
  mutator: (config: Record<string, unknown>) => void
): { configText: string; error: string | null } {
  try {
    return { configText: patchJsoncText(configText, mutator), error: null }
  } catch (err) {
    return { configText, error: toErrorMessage(err) }
  }
}
