import { describe, expect, it } from "vitest"

import {
  acceptsProvider,
  agentsTalking,
  compatibleProviders,
  effectiveProtocol,
  modelsProtocolOf,
} from "@/lib/provider-binding"
import type { ModelProviderInfo, ProviderEndpoint } from "@/lib/types"

function provider(
  id: number,
  endpoints: ProviderEndpoint[]
): ModelProviderInfo {
  return {
    id,
    uid: `u${id}`,
    name: `p${id}`,
    has_key: true,
    no_key: false,
    endpoints,
    models: [],
    preset_id: null,
    sources: [],
    created_at: "",
    updated_at: "",
  }
}

const anthropic: ProviderEndpoint = {
  protocol: "anthropic_messages",
  baseUrl: "https://gw/anthropic",
}
const chat: ProviderEndpoint = {
  protocol: "openai_chat",
  baseUrl: "https://gw/v1",
}

describe("provider binding table", () => {
  // Mirrors `acp::provider_binding::binding_protocols`; the Rust test
  // `only_agents_that_talk_a_provider_format_take_one` pins the same set.
  it("lets exactly the agents that talk a provider format take one", () => {
    expect(
      [
        "claude_code",
        "codex",
        "gemini",
        "antigravity",
        "deepseek",
        "open_code",
        "pi",
        "kimi_code",
        "cline",
        "grok",
        "copilot",
        "zcode",
      ].every(acceptsProvider)
    ).toBe(true)
    expect(["minimax_code", "cursor", "custom:x"].some(acceptsProvider)).toBe(
      false
    )
    expect(agentsTalking("anthropic_messages")).toEqual([
      "claude_code",
      "deepseek",
      "open_code",
      "pi",
      "kimi_code",
      "cline",
      "grok",
      "copilot",
      "zcode",
    ])
    expect(agentsTalking("gemini")).toEqual([
      "gemini",
      "antigravity",
      "open_code",
      "pi",
      "cline",
    ])
    expect(agentsTalking("openai_chat")).toEqual([
      "antigravity",
      "open_code",
      "pi",
      "kimi_code",
      "cline",
      "grok",
      "copilot",
      "zcode",
    ])
  })

  it("matches providers to an agent by the formats they serve", () => {
    const both = provider(1, [chat, anthropic])
    const chatOnly = provider(2, [chat])
    expect(
      compatibleProviders("claude_code", [both, chatOnly]).map((p) => p.id)
    ).toEqual([1])
    expect(compatibleProviders("codex", [both, chatOnly])).toEqual([])
  })

  it("keeps a stored format while both sides still have it", () => {
    const both = provider(1, [chat, anthropic])
    expect(effectiveProtocol("claude_code", both, null)).toBe(
      "anthropic_messages"
    )
    expect(effectiveProtocol("claude_code", both, "openai_chat")).toBe(
      "anthropic_messages"
    )
    expect(effectiveProtocol("claude_code", provider(2, [chat]), null)).toBe(
      null
    )
    expect(effectiveProtocol("claude_code", null, "anthropic_messages")).toBe(
      null
    )
  })

  it("lists models the way each format does", () => {
    expect(modelsProtocolOf("anthropic_messages")).toBe("anthropic")
    expect(modelsProtocolOf("openai_chat")).toBe("openai")
    expect(modelsProtocolOf("openai_responses")).toBe("openai")
    expect(modelsProtocolOf("gemini")).toBe("gemini")
  })
})
