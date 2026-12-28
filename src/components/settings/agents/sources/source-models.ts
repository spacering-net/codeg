// The models a provider source is used with: the value each agent stores them
// in, read and written here so that the forms only deal with ids.

import {
  parseAntigravityBindingModel,
  serializeAntigravityBindingModel,
} from "@/components/settings/antigravity-model-levels"
import {
  CODEX_COMPAT_OVERRIDES,
  parseClaudeProviderModel,
  parseCodexModelConfig,
  serializeClaudeProviderModel,
  serializeCodexModelConfig,
  type AgentType,
} from "@/lib/types"

/** The model a provider source starts on; `null` when its value names none. */
export function mainModelOf(
  kind: AgentType,
  value: string | null | undefined
): string | null {
  const raw = value?.trim()
  if (!raw) return null
  switch (kind) {
    case "claude_code":
      return parseClaudeProviderModel(raw).main ?? null
    case "codex": {
      const config = parseCodexModelConfig(raw)
      return (
        config.default ??
        config.customs[0]?.slug ??
        config.catalog?.selected?.[0] ??
        null
      )
    }
    case "antigravity":
      return parseAntigravityBindingModel(raw).default ?? null
    default:
      return raw
  }
}

/**
 * The value that makes `kind` run on the one model `id`. Claude Code asks for
 * its own models by tier, for sub-agents and small jobs too: on a service that
 * has none of them, every tier is this one.
 */
export function modelValueFor(kind: AgentType, id: string): string | null {
  const model = id.trim()
  if (!model) return null
  switch (kind) {
    case "claude_code":
      return serializeClaudeProviderModel(
        isOwnModel(kind, model)
          ? { main: model }
          : {
              main: model,
              haiku: model,
              sonnet: model,
              opus: model,
              fable: model,
            }
      )
    case "codex":
      // Another vendor's service talks the public Responses API only.
      return serializeCodexModelConfig({
        customs: [
          {
            slug: model,
            base: model,
            ...(isOwnModel(kind, model)
              ? {}
              : { overrides: { ...CODEX_COMPAT_OVERRIDES } }),
          },
        ],
        default: model,
      })
    case "antigravity":
      return serializeAntigravityBindingModel({ default: model })
    default:
      return model
  }
}

/** What an agent's own models are called, in any vendor's spelling. */
const OWN_MODELS: Partial<Record<AgentType, RegExp>> = {
  claude_code: /claude/i,
  codex: /(^|\/)(gpt|codex|o\d)/i,
  gemini: /gemini/i,
  antigravity: /gemini|claude/i,
  deepseek: /deepseek/i,
}

function isOwnModel(kind: AgentType, id: string): boolean {
  return OWN_MODELS[kind]?.test(id) ?? false
}

/** The agents that ask a provider for no model by themselves, whatever it has.
 *  Mirrors `needs_model` of the Rust module `acp::provider_binding`. */
const ALWAYS_TOLD: ReadonlySet<AgentType> = new Set([
  "kimi_code",
  "cline",
  "grok",
  "copilot",
  "zcode",
])

/**
 * Whether `kind` can't start on a service that lists `ids` unless it is told
 * which model: none of them is one it asks for by itself. An empty list says
 * nothing, except of an agent that always has to be told.
 */
export function needsModel(kind: AgentType, ids: readonly string[]): boolean {
  if (ALWAYS_TOLD.has(kind)) return true
  const own = OWN_MODELS[kind]
  return !!own && ids.length > 0 && !ids.some((id) => own.test(id))
}
