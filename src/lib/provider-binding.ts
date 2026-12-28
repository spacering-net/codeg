/**
 * Which agents can use a model provider, and in which wire formats.
 *
 * Mirrors `binding_protocols` of the Rust module `acp::provider_binding`: a
 * provider holds one base URL per format it serves, and a source of it talks
 * one of the formats its agent does. Keep the two tables in step.
 */

import type {
  AgentType,
  ModelProviderInfo,
  ProviderModelsProtocol,
  ProviderProtocol,
} from "@/lib/types"

const BINDING_PROTOCOLS: Partial<
  Record<AgentType, readonly ProviderProtocol[]>
> = {
  claude_code: ["anthropic_messages"],
  // Codex talks to every provider but its own with `wire_api = "responses"`.
  codex: ["openai_responses"],
  gemini: ["gemini"],
  // `agy acp` sends every model call to `AGY_LLM_GATEWAY_URL` once it is set,
  // in the format `AGY_LLM_GATEWAY_WIRE_PROTOCOL` names. Chat Completions
  // first: its Gemini format carries a Vertex-style `labels` object most
  // Gemini-compatible gateways reject.
  antigravity: ["openai_chat", "gemini"],
  // deepseek-acp's official route speaks DeepSeek's Anthropic-compatible
  // Messages API at `DEEPSEEK_BASE_URL`.
  deepseek: ["anthropic_messages"],
  // Both have a client for each. Chat Completions last: it is the one that
  // carries the least of a model's thinking.
  open_code: [
    "openai_responses",
    "anthropic_messages",
    "gemini",
    "openai_chat",
  ],
  pi: ["openai_responses", "anthropic_messages", "gemini", "openai_chat"],
  // `KIMI_MODEL_PROVIDER_TYPE` names the format. Chat Completions first: its
  // Messages client sends the key as `x-api-key` alone.
  kimi_code: ["openai_chat", "anthropic_messages"],
  // It has a client for each.
  cline: ["openai_responses", "openai_chat", "anthropic_messages", "gemini"],
  // A model of its settings names one of them.
  grok: ["openai_responses", "anthropic_messages", "openai_chat"],
  // Its Gemini client is for a service of Google's alone, and an experiment.
  copilot: ["openai_responses", "anthropic_messages", "openai_chat"],
  // It has no client for Gemini.
  zcode: ["openai_responses", "anthropic_messages", "openai_chat"],
}

/** The formats `agent` can talk to a provider in, most preferred first. */
export function bindingProtocols(
  agent: AgentType
): readonly ProviderProtocol[] {
  return BINDING_PROTOCOLS[agent] ?? []
}

export function acceptsProvider(agent: AgentType): boolean {
  return bindingProtocols(agent).length > 0
}

/** The agents that can bind a provider serving `protocol`. */
export function agentsTalking(protocol: ProviderProtocol): AgentType[] {
  return (Object.keys(BINDING_PROTOCOLS) as AgentType[]).filter((agent) =>
    bindingProtocols(agent).includes(protocol)
  )
}

/** The base URL `provider` serves `protocol` at. */
export function endpointUrl(
  provider: Pick<ModelProviderInfo, "endpoints">,
  protocol: ProviderProtocol | null | undefined
): string | null {
  if (!protocol) return null
  return (
    provider.endpoints.find((e) => e.protocol === protocol)?.baseUrl ?? null
  )
}

/** The formats `agent` could bind `provider` in, in the agent's order. */
export function sharedProtocols(
  agent: AgentType,
  provider: Pick<ModelProviderInfo, "endpoints">
): ProviderProtocol[] {
  return bindingProtocols(agent).filter(
    (protocol) => endpointUrl(provider, protocol) != null
  )
}

/** The providers `agent` can bind. */
export function compatibleProviders(
  agent: AgentType,
  providers: readonly ModelProviderInfo[]
): ModelProviderInfo[] {
  return providers.filter((p) => sharedProtocols(agent, p).length > 0)
}

/**
 * The format a binding talks: the stored one while the agent talks it and
 * the provider still serves it, else the agent's first one the provider
 * serves.
 */
export function effectiveProtocol(
  agent: AgentType,
  provider: Pick<ModelProviderInfo, "endpoints"> | null | undefined,
  stored: ProviderProtocol | null | undefined
): ProviderProtocol | null {
  if (!provider) return null
  const shared = sharedProtocols(agent, provider)
  if (stored && shared.includes(stored)) return stored
  return shared[0] ?? null
}

/** How a format lists its models (`ProviderProtocol::models_protocol`). */
export function modelsProtocolOf(
  protocol: ProviderProtocol
): ProviderModelsProtocol {
  switch (protocol) {
    case "anthropic_messages":
      return "anthropic"
    case "gemini":
      return "gemini"
    default:
      return "openai"
  }
}
