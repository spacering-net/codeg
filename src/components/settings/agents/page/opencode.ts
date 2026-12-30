// OpenCode config view, npm options and config patches.

import {
  isProviderEnabled,
  providerBlockForEdit,
  readMainModel,
  readProviderBlocks,
  readSmallModel,
  setProviderBlockBaseUrl,
  setProviderBlockName,
  setProviderBlockNpm,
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

/** A provider of the user's own, as its form edits it. */
export interface OpenCodeBlockDraft {
  name: string
  npm: string
  baseUrl: string
  models: OpenCodeModelDraft[]
}

export interface OpenCodeModelDraft {
  /** What the file has it under; `null` for one added here. */
  from: string | null
  id: string
  name: string
}

export function openCodeBlockDraft(
  block: OpenCodeProviderBlock
): OpenCodeBlockDraft {
  const { name, npm, baseUrl, modelIds, models } = block
  return {
    name,
    npm,
    baseUrl,
    models: modelIds.map((id) => ({
      from: id,
      id,
      name: models[id]?.name ?? "",
    })),
  }
}

/** Its models as picked from the provider's list: one that stays keeps what
 *  the form says of it. */
export function withPickedModels(
  models: readonly OpenCodeModelDraft[],
  ids: readonly string[]
): OpenCodeModelDraft[] {
  return ids.map(
    (id) =>
      models.find((model) => model.id === id) ?? { from: null, id, name: id }
  )
}

/** The first model id the form has twice. */
export function doubledModel(
  models: readonly OpenCodeModelDraft[]
): string | null {
  const ids = models.map(({ id }) => id.trim()).filter(Boolean)
  return ids.find((id, index) => ids.indexOf(id) !== index) ?? null
}

/** Puts the form into the config: a model keeps the fields the form doesn't
 *  show, under a new id too, and one left without an id goes. */
export function applyOpenCodeBlock(
  config: Record<string, unknown>,
  id: string,
  draft: OpenCodeBlockDraft
): void {
  const { block, shape } = providerBlockForEdit(config, id)
  const was = readProviderBlocks(config)[id]
  if (draft.name !== was?.name) setProviderBlockName(block, draft.name)
  if (draft.npm !== was?.npm) setProviderBlockNpm(block, shape, draft.npm)
  if (draft.baseUrl !== was?.baseUrl) {
    setProviderBlockBaseUrl(block, shape, draft.baseUrl)
  }

  const held = asObjectRecord(block.models) ?? {}
  const models: Record<string, unknown> = {}
  for (const model of draft.models) {
    const modelId = model.id.trim()
    if (!modelId) continue
    const before = model.from === null ? null : asObjectRecord(held[model.from])
    const name = model.name.trim()
    if (before && modelId === model.from && name === (before.name ?? "")) {
      models[modelId] = before
      continue
    }
    const next: Record<string, unknown> = { ...before }
    if (name) next.name = name
    else delete next.name
    // Some files have the id a second time, next to the name.
    delete next.id
    models[modelId] = next
  }
  if (Object.keys(models).length > 0) block.models = models
  else delete block.models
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
