import { describe, expect, it } from "vitest"

import {
  buildRateIndex,
  coveragePercent,
  estimateItemCost,
  estimateReportCost,
  pickRate,
  resolveRate,
  type ModelApiRate,
} from "./model-api-rates"
import type { OpenCodeCatalogProvider, TokenUsageBreakdownItem } from "./types"

function model(
  over: Partial<OpenCodeCatalogProvider["models"][number]> & { id: string }
): OpenCodeCatalogProvider["models"][number] {
  return {
    name: over.id,
    reasoning: false,
    tool_call: true,
    context: 200_000,
    cost_in: 3,
    cost_out: 15,
    cost_cache_read: 0.3,
    cost_cache_write: 3.75,
    ...over,
  }
}

function provider(
  id: string,
  models: OpenCodeCatalogProvider["models"],
  over: Partial<OpenCodeCatalogProvider> = {}
): OpenCodeCatalogProvider {
  return {
    id,
    name: id,
    npm: null,
    env: [],
    doc: null,
    auth_kind: "api",
    models,
    ...over,
  }
}

function item(
  key: string,
  over: Partial<TokenUsageBreakdownItem> = {}
): TokenUsageBreakdownItem {
  return {
    key,
    label: key,
    input_tokens: 0,
    output_tokens: 0,
    cache_creation_tokens: 0,
    cache_read_tokens: 0,
    total_tokens: 0,
    turn_count: 1,
    conversation_count: 1,
    ...over,
  }
}

function rate(over: Partial<ModelApiRate> = {}): ModelApiRate {
  return {
    providerId: "anthropic",
    id: "claude-sonnet-4-5",
    name: "Claude Sonnet 4.5",
    input: 3,
    output: 15,
    cacheRead: 0.3,
    cacheWrite: 3.75,
    ...over,
  }
}

const CATALOG: OpenCodeCatalogProvider[] = [
  provider("anthropic", [
    model({
      id: "claude-sonnet-4-5",
      name: "Claude Sonnet 4.5",
    }),
  ]),
  provider("openrouter", [
    model({
      id: "claude-sonnet-4-5",
      name: "Claude Sonnet 4.5",
      cost_in: 3.3,
      cost_out: 16.5,
      cost_cache_read: 0.33,
      cost_cache_write: 4.125,
    }),
    model({
      id: "gpt-5",
      name: "GPT-5",
      cost_in: 1.25,
      cost_out: 10,
      cost_cache_read: 0.125,
      cost_cache_write: null,
    }),
  ]),
  provider("openai", [
    model({
      id: "gpt-5",
      name: "GPT-5",
      cost_in: 1.25,
      cost_out: 10,
      cost_cache_read: 0.125,
      cost_cache_write: null,
    }),
    model({
      id: "gpt-5.3",
      name: "GPT-5.3",
      cost_in: 1.75,
      cost_out: 14,
      cost_cache_read: 0.175,
      cost_cache_write: null,
    }),
  ]),
  provider("xai", [
    model({
      id: "grok-4",
      name: "Grok 4",
      cost_in: 3,
      cost_out: 15,
      cost_cache_read: 0.75,
      cost_cache_write: null,
    }),
  ]),
]

describe("resolveRate", () => {
  const index = buildRateIndex(CATALOG)

  it("matches an exact catalog id", () => {
    expect(resolveRate(index, "claude-sonnet-4-5")?.providerId).toBe(
      "anthropic"
    )
  })

  it("strips a dated snapshot suffix", () => {
    expect(resolveRate(index, "claude-sonnet-4-5-20250929")?.id).toBe(
      "claude-sonnet-4-5"
    )
  })

  it("honors an explicit provider prefix", () => {
    expect(resolveRate(index, "openrouter/claude-sonnet-4-5")?.providerId).toBe(
      "openrouter"
    )
  })

  it("matches a display name", () => {
    expect(resolveRate(index, "Claude Sonnet 4.5")?.id).toBe(
      "claude-sonnet-4-5"
    )
  })

  it("does not let gpt-5 steal gpt-5.3", () => {
    expect(resolveRate(index, "gpt-5.3")?.id).toBe("gpt-5.3")
    expect(resolveRate(index, "gpt-5")?.id).toBe("gpt-5")
  })

  it("accepts a numeric build suffix on an otherwise exact id", () => {
    expect(resolveRate(index, "grok-4-0709")?.id).toBe("grok-4")
  })

  it("does not invent a rate for an unknown or folded key", () => {
    expect(resolveRate(index, "mystery-model-9")).toBeNull()
    expect(resolveRate(index, "__unknown__")).toBeNull()
    expect(resolveRate(index, "__other__")).toBeNull()
    expect(resolveRate(index, "")).toBeNull()
  })
})

describe("pickRate", () => {
  it("prefers the lab listing when two providers disagree", () => {
    expect(
      pickRate([
        rate({ providerId: "openrouter", input: 9 }),
        rate({ providerId: "anthropic", input: 3 }),
      ])?.providerId
    ).toBe("anthropic")
  })

  it("lets the maker's own listing win over clouds that disagree", () => {
    expect(
      pickRate([
        rate({ providerId: "azure", cacheRead: 0.5 }),
        rate({ providerId: "amazon-bedrock", input: 3.6 }),
        rate({ providerId: "anthropic", input: 3 }),
      ])?.providerId
    ).toBe("anthropic")
  })

  it("refuses to guess when hosts disagree and no maker lists the id", () => {
    expect(
      pickRate([
        rate({ providerId: "amazon-bedrock", input: 3.6 }),
        rate({ providerId: "azure", input: 3.3 }),
        rate({ providerId: "openrouter", input: 3 }),
      ])
    ).toBeNull()
  })

  it("still lets a lone host decide over disagreeing resellers", () => {
    expect(
      pickRate([
        rate({ providerId: "openrouter", input: 3.3 }),
        rate({ providerId: "groq", input: 3 }),
      ])?.providerId
    ).toBe("groq")
  })

  it("stays ambiguous when the maker's own hits disagree", () => {
    const index = buildRateIndex([
      provider("anthropic", [
        model({ id: "model", cost_in: 2 }),
        model({ id: "model-20260101", cost_in: 8 }),
      ]),
    ])
    // A newer snapshot the catalog does not list reaches both via the date
    // strip; neither is its price.
    expect(resolveRate(index, "model-20270101")).toBeNull()
  })

  it("ranks a model's own maker above a maker that also hosts it", () => {
    expect(
      pickRate([
        rate({ providerId: "alibaba", id: "kimi-k3", input: 4 }),
        rate({ providerId: "moonshotai", id: "kimi-k3", input: 3 }),
      ])?.providerId
    ).toBe("moonshotai")
  })

  it("collapses identical prices", () => {
    expect(
      pickRate([
        rate({ providerId: "openrouter" }),
        rate({ providerId: "anthropic" }),
      ])?.providerId
    ).toBe("anthropic")
  })
})

describe("estimateItemCost", () => {
  it("applies the four official list buckets", () => {
    const cost = estimateItemCost(
      item("claude-sonnet-4-5", {
        input_tokens: 1_000_000,
        output_tokens: 1_000_000,
        cache_creation_tokens: 1_000_000,
        cache_read_tokens: 1_000_000,
      }),
      rate()
    )
    expect(cost.usd).toBeCloseTo(3 + 15 + 3.75 + 0.3)
    expect(cost.pricedTokens).toBe(4_000_000)
    expect(cost.unpricedTokens).toBe(0)
  })

  it("leaves cache tokens unpriced when the catalog omitted that rate", () => {
    const cost = estimateItemCost(
      item("gpt-5", {
        input_tokens: 1_000_000,
        cache_read_tokens: 500_000,
        cache_creation_tokens: 100_000,
      }),
      rate({ cacheRead: null, cacheWrite: null, input: 1.25, output: 10 })
    )
    expect(cost.usd).toBeCloseTo(1.25)
    expect(cost.pricedTokens).toBe(1_000_000)
    expect(cost.unpricedTokens).toBe(600_000)
  })

  it("returns no dollar amount when nothing could be priced", () => {
    const cost = estimateItemCost(
      item("mystery", { input_tokens: 10, output_tokens: 4 }),
      null
    )
    expect(cost.usd).toBeNull()
    expect(cost.unpricedTokens).toBe(14)
  })
})

describe("estimateReportCost", () => {
  const index = buildRateIndex(CATALOG)

  it("sums only the priced models and reports coverage", () => {
    const report = estimateReportCost(
      [
        item("claude-sonnet-4-5", {
          input_tokens: 1_000_000,
          total_tokens: 1_000_000,
        }),
        item("mystery-model", {
          input_tokens: 250_000,
          total_tokens: 250_000,
        }),
      ],
      index
    )
    expect(report.usd).toBeCloseTo(3)
    expect(report.pricedTokens).toBe(1_000_000)
    expect(report.unpricedTokens).toBe(250_000)
    expect(report.coverage).toBeCloseTo(0.8)
    expect(report.pricedModels).toBe(1)
    expect(report.unpricedModels).toBe(1)
  })
})

describe("catalog identity boundaries", () => {
  it("keeps an exact dated price ahead of an alias", () => {
    const index = buildRateIndex([
      provider("anthropic", [
        model({ id: "model-20260101", cost_in: 8 }),
        model({ id: "model", cost_in: 2 }),
      ]),
    ])
    expect(resolveRate(index, "model")?.input).toBe(2)
    expect(resolveRate(index, "model-20260101")?.input).toBe(8)
  })

  it("never borrows another provider's missing published price", () => {
    const index = buildRateIndex([
      provider("openai", [model({ id: "model" })]),
      provider("other", [
        model({
          id: "model",
          cost_in: null,
          cost_out: null,
          cost_cache_read: null,
          cost_cache_write: null,
        }),
      ]),
    ])
    const own = resolveRate(index, "other/model")
    expect(own?.input).toBeNull()
    expect(
      estimateItemCost(item("other/model", { input_tokens: 100 }), own).usd
    ).toBeNull()
    expect(resolveRate(index, "missing/model")).toBeNull()
  })

  it("treats invalid rates as unpublished and zero rates as published", () => {
    const index = buildRateIndex([
      provider("openai", [
        model({
          id: "model",
          cost_in: -1,
          cost_out: 0,
        }),
      ]),
    ])
    expect(resolveRate(index, "model")?.input).toBeNull()
    const result = estimateItemCost(
      item("model", {
        input_tokens: 100,
        output_tokens: 50,
      }),
      resolveRate(index, "model")
    )
    expect(result).toEqual({ usd: 0, pricedTokens: 50, unpricedTokens: 100 })
  })
})

// The listing shapes below are taken from the live models.dev catalog: a
// maker and a cloud selling the same id with different cache prices, and a
// reseller that leaves a bucket unpublished.
describe("maker listings", () => {
  const sol = {
    id: "gpt-5.6-sol",
    cost_in: 4,
    cost_out: 20,
    cost_cache_read: 0.4,
    cost_cache_write: 5,
  }
  const index = buildRateIndex([
    provider("azure", [
      model({ ...sol, cost_cache_read: 0.5, cost_cache_write: 6.25 }),
      model({
        id: "claude-sonnet-5-5",
        cost_in: 2,
        cost_out: 10,
        cost_cache_read: 0.2,
        cost_cache_write: 2.5,
      }),
      model({
        id: "deepseek-v4-flash",
        cost_in: 0.19,
        cost_out: 0.51,
        cost_cache_read: null,
        cost_cache_write: null,
      }),
    ]),
    provider("opencode", [
      model(sol),
      model({
        id: "kimi-k3",
        cost_in: 3,
        cost_out: 15,
        cost_cache_read: 0.3,
        cost_cache_write: null,
      }),
    ]),
    provider("openai", [model(sol)]),
    provider("anthropic", [
      model({
        id: "claude-sonnet-5-5",
        cost_in: 2,
        cost_out: 10,
        cost_cache_read: 0.1,
        cost_cache_write: 2.5,
      }),
    ]),
    provider("deepseek", [
      model({
        id: "deepseek-v4-flash",
        cost_in: 0.15,
        cost_out: 0.6,
        cost_cache_read: 0.003,
        cost_cache_write: null,
      }),
    ]),
    provider("moonshotai", [
      model({
        id: "kimi-k3",
        cost_in: 3,
        cost_out: 15,
        cost_cache_read: 0.3,
        cost_cache_write: 3,
      }),
    ]),
  ])

  it("prices a model at its maker's rate when a cloud disagrees", () => {
    const sonnet = resolveRate(index, "claude-sonnet-5-5")
    expect(sonnet?.providerId).toBe("anthropic")
    expect(sonnet?.cacheRead).toBe(0.1)

    const gpt = resolveRate(index, "gpt-5.6-sol")
    expect(gpt?.providerId).toBe("openai")
    expect(
      estimateItemCost(
        item("gpt-5.6-sol", {
          input_tokens: 1_000_000,
          output_tokens: 1_000_000,
          cache_creation_tokens: 1_000_000,
          cache_read_tokens: 1_000_000,
        }),
        gpt
      ).usd
    ).toBeCloseTo(4 + 20 + 5 + 0.4)

    expect(resolveRate(index, "deepseek-v4-flash")?.providerId).toBe("deepseek")
    expect(resolveRate(index, "kimi-k3")?.providerId).toBe("moonshotai")
  })

  it("still honors an explicit cloud prefix", () => {
    expect(resolveRate(index, "azure/gpt-5.6-sol")?.cacheRead).toBe(0.5)
  })

  it("never fills a bucket the maker leaves unpublished from a cloud", () => {
    const hosted = buildRateIndex([
      provider("azure", [
        model({
          id: "deepseek-v4-flash",
          cost_in: 0.19,
          cost_out: 0.51,
          cost_cache_read: 0.05,
          cost_cache_write: 0.25,
        }),
      ]),
      provider("deepseek", [
        model({
          id: "deepseek-v4-flash",
          cost_in: 0.15,
          cost_out: 0.6,
          cost_cache_read: 0.003,
          cost_cache_write: null,
        }),
      ]),
    ])
    const flash = resolveRate(hosted, "deepseek-v4-flash")
    expect(flash?.providerId).toBe("deepseek")
    expect(flash?.cacheWrite).toBeNull()
    expect(
      estimateItemCost(
        item("deepseek-v4-flash", {
          input_tokens: 1_000_000,
          cache_creation_tokens: 10,
        }),
        flash
      )
    ).toEqual({ usd: 0.15, pricedTokens: 1_000_000, unpricedTokens: 10 })
  })
})

describe("coveragePercent", () => {
  it("floors, so a partial estimate never reads as complete", () => {
    expect(coveragePercent(995, 5)).toBe("99")
    expect(coveragePercent(1, 1)).toBe("50")
  })

  it("never shows 0% next to a priced amount", () => {
    expect(coveragePercent(1, 999)).toBe("<1")
    expect(coveragePercent(10, 990)).toBe("1")
  })

  it("stays below 100 while any token is unpriced", () => {
    // Floating-point division rounds this ratio up to exactly 100.
    expect(coveragePercent(9_007_199_254_740_989, 1)).toBe("99")
    expect(coveragePercent(5, 0)).toBe("100")
  })

  it("is 0 when nothing was priced", () => {
    expect(coveragePercent(0, 50)).toBe("0")
    expect(coveragePercent(0, 0)).toBe("0")
  })
})

describe("explicit provider scope", () => {
  it("prices `provider/model` from that provider alone", () => {
    // Live catalog shape: Tempr's own id is the literal string
    // `cerebras/qwen-3.8-27b`, with the cache read left unpublished.
    const index = buildRateIndex([
      provider("cerebras", [
        model({
          id: "qwen-3.8-27b",
          cost_in: 0.99,
          cost_out: 1.49,
          cost_cache_read: 0.99,
          cost_cache_write: null,
        }),
      ]),
      provider("tempr", [
        model({
          id: "cerebras/qwen-3.8-27b",
          cost_in: 0.99,
          cost_out: 1.49,
          cost_cache_read: null,
          cost_cache_write: null,
        }),
      ]),
    ])
    const rate = resolveRate(index, "cerebras/qwen-3.8-27b")
    expect(rate?.providerId).toBe("cerebras")
    expect(rate?.cacheRead).toBe(0.99)
  })

  it("keeps a provider's unpublished price over a reseller's literal id", () => {
    const index = buildRateIndex([
      provider("custom", [
        model({
          id: "foo",
          cost_in: null,
          cost_out: null,
          cost_cache_read: null,
          cost_cache_write: null,
        }),
      ]),
      provider("groq", [model({ id: "custom/foo", cost_in: 1 })]),
    ])
    const rate = resolveRate(index, "custom/foo")
    expect(rate?.providerId).toBe("custom")
    expect(
      estimateItemCost(item("custom/foo", { input_tokens: 1_000_000 }), rate)
        .usd
    ).toBeNull()
  })

  it("abstains when a dated key reaches the provider's disagreeing snapshots", () => {
    const index = buildRateIndex([
      provider("openai", [
        model({ id: "gpt-4o", cost_in: 2.5, cost_out: 10 }),
        model({ id: "gpt-4o-2024-05-13", cost_in: 5, cost_out: 15 }),
      ]),
    ])
    expect(resolveRate(index, "openai/gpt-4o-20240513")).toBeNull()
    expect(resolveRate(index, "gpt-4o-20240513")).toBeNull()
    expect(resolveRate(index, "openai/gpt-4o-2024-05-13")?.input).toBe(5)
  })

  it("falls back from an unlisted dated key to the provider's own snapshots", () => {
    const index = buildRateIndex([
      provider("anthropic", [
        model({ id: "claude-x", cost_in: 3 }),
        model({ id: "claude-x-20250101", cost_in: 3 }),
      ]),
      // A reseller whose raw id is the scoped alias, at its own price.
      provider("tempr", [model({ id: "anthropic/claude-x", cost_in: 9 })]),
    ])
    const rate = resolveRate(index, "anthropic/claude-x-20990101")
    expect(rate?.providerId).toBe("anthropic")
    expect(rate?.input).toBe(3)
  })

  it("still reads a reseller's own `vendor/model` id", () => {
    const index = buildRateIndex([
      provider("openrouter", [model({ id: "acme/model-x", cost_in: 1 })]),
    ])
    expect(resolveRate(index, "acme/model-x")?.providerId).toBe("openrouter")
  })
})

describe("makers that also host other labs' models", () => {
  it("never outrank a host for a model they do not make", () => {
    // Live catalog shape: Moonshot does not list `kimi-k2.5`, Alibaba CN and
    // Azure both host it at different prices.
    const index = buildRateIndex([
      provider("alibaba-cn", [
        model({ id: "kimi-k2.5", cost_in: 0.574, cost_out: 2.411 }),
      ]),
      provider("azure", [
        model({ id: "kimi-k2.5", cost_in: 0.6, cost_out: 3 }),
      ]),
    ])
    expect(resolveRate(index, "kimi-k2.5")?.providerId).toBe("azure")
  })

  it("still rank as maker for their own model families", () => {
    const index = buildRateIndex([
      provider("reseller", [
        model({ id: "qwen3.5-plus", cost_in: 0.12, cost_out: 0.69 }),
        model({ id: "mistral-large-latest", cost_in: 0.9, cost_out: 2.7 }),
      ]),
      provider("alibaba-cn", [
        model({ id: "qwen3.5-plus", cost_in: 0.115, cost_out: 0.688 }),
      ]),
      provider("alibaba", [
        model({
          id: "qwen3.5-plus",
          cost_in: 0.4,
          cost_out: 2.4,
          cost_cache_read: null,
          cost_cache_write: 0.5,
        }),
      ]),
      provider("azure", [
        model({ id: "mistral-large-latest", cost_in: 0.8, cost_out: 2.4 }),
      ]),
      provider("mistral", [
        model({
          id: "mistral-large-latest",
          cost_in: 0.7,
          cost_out: 2.1,
          cost_cache_read: 0.07,
          cost_cache_write: null,
        }),
        model({ id: "glm-5.3", cost_in: 1.6, cost_out: 5 }),
      ]),
      provider("zai", [
        model({
          id: "glm-5.3",
          cost_in: 1.4,
          cost_out: 4.4,
          cost_cache_read: 0.26,
          cost_cache_write: 0,
        }),
      ]),
    ])
    expect(resolveRate(index, "qwen3.5-plus")?.providerId).toBe("alibaba")
    expect(resolveRate(index, "mistral-large-latest")?.providerId).toBe(
      "mistral"
    )
    expect(resolveRate(index, "glm-5.3")?.providerId).toBe("zai")
  })

  it("recognizes additional pure labs as makers", () => {
    const index = buildRateIndex([
      provider("reseller", [
        model({ id: "sonar-pro", cost_in: 3.5, cost_out: 16 }),
        model({ id: "command-a-reasoning-08-2025", cost_in: 3, cost_out: 12 }),
      ]),
      provider("perplexity", [
        model({
          id: "sonar-pro",
          cost_in: 3,
          cost_out: 15,
          cost_cache_read: null,
          cost_cache_write: null,
        }),
      ]),
      provider("cohere", [
        model({
          id: "command-a-reasoning-08-2025",
          cost_in: 2.5,
          cost_out: 10,
          cost_cache_read: null,
          cost_cache_write: null,
        }),
      ]),
    ])
    expect(resolveRate(index, "sonar-pro")?.providerId).toBe("perplexity")
    expect(resolveRate(index, "command-a-reasoning-08-2025")?.providerId).toBe(
      "cohere"
    )
  })
})

describe("harness modifiers, version punctuation, and preview fallbacks", () => {
  const index = buildRateIndex([
    provider("google", [
      model({
        id: "gemini-4-neon",
        name: "Gemini 4 Neon",
        cost_in: 3,
        cost_out: 15,
        cost_cache_read: 0.15,
        cost_cache_write: null,
      }),
      model({
        id: "gemini-3.8-flash",
        name: "Gemini 3.8 Flash",
        cost_in: 0.75,
        cost_out: 3.75,
        cost_cache_read: 0.075,
        cost_cache_write: null,
      }),
      model({
        id: "gemini-3.1-pro-preview",
        name: "Gemini 3.1 Pro Preview",
        cost_in: 2,
        cost_out: 12,
        cost_cache_read: 0.2,
        cost_cache_write: null,
      }),
    ]),
    provider("anthropic", [
      model({
        id: "claude-opus-5-5",
        name: "Claude Opus 5.5",
        cost_in: 4,
        cost_out: 20,
        cost_cache_read: 0.2,
        cost_cache_write: 5,
      }),
      model({
        id: "claude-opus-4-6",
        name: "Claude Opus 4.6",
        cost_in: 5,
        cost_out: 25,
        cost_cache_read: 0.5,
        cost_cache_write: 6.25,
      }),
      model({
        id: "claude-sonnet-4-5-20250929",
        name: "Claude Sonnet 4.5 (2025-09-29)",
        cost_in: 3.5,
        cost_out: 17.5,
        cost_cache_read: 0.35,
        cost_cache_write: 4.375,
      }),
      model({
        id: "claude-sonnet-4-5",
        name: "Claude Sonnet 4.5",
        cost_in: 3,
        cost_out: 15,
        cost_cache_read: 0.3,
        cost_cache_write: 3.75,
      }),
    ]),
    provider("amazon-bedrock", [
      model({
        id: "us.anthropic.claude-opus-5-5",
        name: "Claude Opus 5.5 (US)",
        cost_in: 4.4,
        cost_out: 22,
        cost_cache_read: 0.22,
        cost_cache_write: 5.5,
      }),
    ]),
    provider("openrouter", [
      model({
        id: "anthropic/claude-opus-5.5",
        name: "Claude Opus 5.5",
        cost_in: 4.1,
        cost_out: 20.5,
        cost_cache_read: 0.21,
        cost_cache_write: 5.1,
      }),
    ]),
    // Resellers listing dotted or -thinking variants at disagreeing / incomplete rates.
    provider("reseller-a", [
      model({
        id: "claude-opus-5.5",
        name: "Claude Opus 5.5",
        cost_in: 1.6,
        cost_out: 8,
        cost_cache_read: 0.2,
        cost_cache_write: 3.2,
      }),
      model({
        id: "claude-opus-4-6-thinking",
        name: "Claude Opus 4.6 (Thinking)",
        cost_in: 5,
        cost_out: 25,
        cost_cache_read: null,
        cost_cache_write: null,
      }),
      model({
        id: "gemini-3.1-pro",
        name: "Gemini 3.1 Pro",
        cost_in: 2.02,
        cost_out: 12.12,
        cost_cache_read: 0.2,
        cost_cache_write: null,
      }),
    ]),
    provider("reseller-b", [
      model({
        id: "claude-opus-5.5",
        name: "Claude Opus 5.5",
        cost_in: 4.5,
        cost_out: 22.5,
        cost_cache_read: 0.23,
        cost_cache_write: 5.6,
      }),
      model({
        id: "gemini-3.1-pro",
        name: "Gemini 3.1 Pro",
        cost_in: 2,
        cost_out: 12,
        cost_cache_read: 0.2,
        cost_cache_write: null,
      }),
    ]),
    provider("stepfun", [
      model({ id: "step-5", cost_in: 1.05, cost_out: 3 }),
      model({ id: "step-5-preview", cost_in: 1.0, cost_out: 2.9 }),
    ]),
    provider("other", [
      model({
        id: "model",
        cost_in: null,
        cost_out: null,
        cost_cache_read: null,
        cost_cache_write: null,
      }),
      model({
        id: "model-1",
        cost_in: null,
        cost_out: null,
        cost_cache_read: null,
        cost_cache_write: null,
      }),
    ]),
  ])

  it("strips Antigravity reasoning and effort suffixes to match the maker", () => {
    for (const id of [
      "gemini-4-neon-minimal",
      "gemini-4-neon-none",
      "gemini-4-neon-low",
      "gemini-4-neon-medium",
      "gemini-4-neon-high",
      "gemini-4-neon-xhigh",
    ]) {
      const hit = resolveRate(index, id)
      expect(hit?.providerId, id).toBe("google")
      expect(hit?.id, id).toBe("gemini-4-neon")
    }
    expect(resolveRate(index, "claude-opus-5-5-medium")?.providerId).toBe(
      "anthropic"
    )
    expect(resolveRate(index, "claude-opus-4-6-thinking-high")?.id).toBe(
      "claude-opus-4-6"
    )
    expect(resolveRate(index, "google/gemini-4-neon-xhigh")?.id).toBe(
      "gemini-4-neon"
    )
  })

  it("prefers the maker over a reseller-only -thinking listing when unscoped, but honors explicit reseller scope", () => {
    const unscoped = resolveRate(index, "claude-opus-4-6-thinking")
    expect(unscoped?.providerId).toBe("anthropic")
    expect(unscoped?.cacheRead).toBe(0.5)

    const scoped = resolveRate(index, "reseller-a/claude-opus-4-6-thinking")
    expect(scoped?.providerId).toBe("reseller-a")
    expect(scoped?.cacheRead).toBeNull()
  })

  it("strips legacy parenthetical display-name modifiers", () => {
    expect(resolveRate(index, "Claude Opus 4.6 (Thinking)")?.providerId).toBe(
      "anthropic"
    )
    expect(resolveRate(index, "Gemini 4 Neon (XHigh)")?.providerId).toBe(
      "google"
    )
  })

  it("strips context-window bracket tags while preserving exact dated snapshots", () => {
    expect(resolveRate(index, "claude-opus-5-5[1m]")?.id).toBe(
      "claude-opus-5-5"
    )
    expect(resolveRate(index, "anthropic/claude-opus-5-5[1m]")?.id).toBe(
      "claude-opus-5-5"
    )
    // Exact dated snapshot ($3.5) wins over undated alias ($3.0).
    expect(resolveRate(index, "claude-sonnet-4-5-20250929[1m]")?.input).toBe(
      3.5
    )
  })

  it("matches dot and hyphen version spellings without letting resellers shadow the maker", () => {
    const dotted = resolveRate(index, "claude-opus-5.5")
    expect(dotted?.providerId).toBe("anthropic")
    expect(dotted?.id).toBe("claude-opus-5-5")

    expect(resolveRate(index, "claude-opus-5.5[1m]")?.providerId).toBe(
      "anthropic"
    )
    expect(resolveRate(index, "gemini-3-8-flash")?.providerId).toBe("google")
    expect(
      resolveRate(index, "openrouter/anthropic/claude-opus-5-5")?.input
    ).toBe(4.1)
  })

  it("strips colon thinking/extended suffixes, Vertex @dates, and Bedrock -v1:0 tags", () => {
    expect(resolveRate(index, "claude-sonnet-4-5:thinking")?.providerId).toBe(
      "anthropic"
    )
    expect(
      resolveRate(index, "anthropic/claude-sonnet-4-5:extended")?.providerId
    ).toBe("anthropic")
    // Vertex @YYYYMMDD keeps the exact dated price ahead of the undated alias.
    expect(resolveRate(index, "claude-sonnet-4-5@20250929")?.input).toBe(3.5)
    expect(
      resolveRate(index, "us.anthropic.claude-opus-5-5-v1:0")?.providerId
    ).toBe("amazon-bedrock")
  })

  it("falls back to a preview-only maker model without overriding a GA listing", () => {
    expect(resolveRate(index, "gemini-3.1-pro-low")?.id).toBe(
      "gemini-3.1-pro-preview"
    )
    expect(resolveRate(index, "google/gemini-3.1-pro-high")?.id).toBe(
      "gemini-3.1-pro-preview"
    )
    // step-5 and step-5-preview both exist on stepfun at different prices.
    expect(resolveRate(index, "step-5")?.input).toBe(1.05)
    expect(resolveRate(index, "step-5-preview")?.input).toBe(1.0)
  })

  it("never strips pricing or model-tier suffixes or borrows across providers", () => {
    expect(resolveRate(index, "google/gemini-4-neon:free")).toBeNull()
    expect(resolveRate(index, "gemini-4-neon:free")).toBeNull()
    expect(resolveRate(index, "gemini-4-neon:online")).toBeNull()
    expect(resolveRate(index, "gemini-4-neon-max")).toBeNull()
    expect(resolveRate(index, "gemini-4-neon-pro")).toBeNull()
    expect(resolveRate(index, "missing/claude-opus-5-5[1m]")).toBeNull()
    expect(resolveRate(index, "other/model[1m]")?.input).toBeNull()
    expect(resolveRate(index, "other/model-1-high")?.input).toBeNull()
    // Disagreed maker snapshots stay ambiguous even with a trailing [1m].
    expect(resolveRate(index, "claude-sonnet-4-5-20990101[1m]")).toBeNull()
  })

  it("does not fall through when resellers disagree on an exact release id", () => {
    const ambiguous = buildRateIndex([
      provider("alibaba", [
        model({ id: "qwen3-235b-a22b", cost_in: 0.7, cost_out: 2.8 }),
      ]),
      provider("xai", [model({ id: "grok-4", cost_in: 3, cost_out: 15 })]),
      provider("reseller-1", [
        model({ id: "qwen3-235b-a22b-2507", cost_in: 0.2, cost_out: 0.6 }),
        model({ id: "grok-4-0709", cost_in: 2.5, cost_out: 12 }),
        model({ id: "custom-1-high", cost_in: 1, cost_out: 4 }),
      ]),
      provider("reseller-2", [
        model({ id: "qwen3-235b-a22b-2507", cost_in: 0.5, cost_out: 2 }),
        model({ id: "grok-4-0709", cost_in: 3.5, cost_out: 16 }),
        model({ id: "custom-1-high", cost_in: 2, cost_out: 8 }),
      ]),
      provider("reseller-3", [
        model({ id: "custom-1", cost_in: 0.5, cost_out: 2 }),
      ]),
    ])
    expect(resolveRate(ambiguous, "qwen3-235b-a22b-2507")).toBeNull()
    expect(resolveRate(ambiguous, "grok-4-0709")).toBeNull()
    // Reseller-only base `custom-1` must not break a tie between disagreeing
    // resellers on `custom-1-high`.
    expect(resolveRate(ambiguous, "custom-1-high")).toBeNull()
  })

  it("does not strip size-tier words off single-word model families", () => {
    const tiered = buildRateIndex([
      provider("reseller", [
        model({ id: "mistral", cost_in: 0.5, cost_out: 1.5 }),
        model({ id: "magistral", cost_in: 0.8, cost_out: 2.4 }),
      ]),
    ])
    expect(resolveRate(tiered, "mistral-medium")).toBeNull()
    expect(resolveRate(tiered, "magistral-medium")).toBeNull()
  })

  it("honors an exact scoped :thinking listing with its own rate before stripping", () => {
    const thinking = buildRateIndex([
      provider("google", [
        model({ id: "gemini-2.5-flash", cost_in: 0.15, cost_out: 0.6 }),
      ]),
      provider("openrouter", [
        model({
          id: "google/gemini-2.5-flash:thinking",
          cost_in: 0.15,
          cost_out: 3.5,
        }),
      ]),
    ])
    expect(
      resolveRate(thinking, "google/gemini-2.5-flash:thinking")?.output
    ).toBe(3.5)
  })

  it("keeps a provider's own date-stripped listing over a reseller's literal dated id", () => {
    const dated = buildRateIndex([
      provider("deepseek", [
        model({ id: "deepseek-v9-pro", cost_in: 0.66, cost_out: 1.98 }),
      ]),
      provider("router", [
        model({
          id: "deepseek/deepseek-v9-pro-20990101",
          cost_in: 0.87,
          cost_out: 1.78,
        }),
      ]),
    ])
    const rate = resolveRate(dated, "deepseek/deepseek-v9-pro-20990101")
    expect(rate?.providerId).toBe("deepseek")
    expect(rate?.input).toBe(0.66)
  })

  it("never lets a looser spelling hide a display name matched as spelled", () => {
    const named = buildRateIndex([
      // Resellers disagree on the hyphen respelling of the name below.
      provider("reseller-1", [
        model({ id: "acme-llama-3-3-70b", cost_in: 0.1, cost_out: 0.3 }),
        model({ id: "acme-coder", cost_in: 1.1, cost_out: 2.2 }),
      ]),
      provider("reseller-2", [
        model({ id: "acme-llama-3-3-70b", cost_in: 0.2, cost_out: 0.6 }),
      ]),
      provider("router", [
        model({
          id: "acme/llama-3.3-70b-instruct-x",
          name: "Acme Llama 3.3 70B",
          cost_in: 0.13,
          cost_out: 0.39,
        }),
        // A distinct, cheaper product, not an effort setting of `acme-coder`.
        model({
          id: "acme/coder:low",
          name: "Acme Coder Low",
          cost_in: 0.14,
          cost_out: 0.28,
        }),
        model({ id: "x-ai/grok-9.20", cost_in: 1.25, cost_out: 2.5 }),
      ]),
      provider("reseller-3", [
        model({ id: "grok-9-20", cost_in: 1.42, cost_out: 2.83 }),
      ]),
    ])
    expect(resolveRate(named, "Acme Llama 3.3 70B")?.input).toBe(0.13)
    expect(resolveRate(named, "Acme Coder Low")?.input).toBe(0.14)
    // `x-ai/grok-9.20` already lists `grok-9.20` as spelled.
    expect(resolveRate(named, "grok-9.20")?.providerId).toBe("router")
  })

  it("keeps ambiguous ids ambiguous instead of borrowing a looser listing", () => {
    const loose = buildRateIndex([
      provider("openai", [
        model({ id: "gpt-9o", name: "GPT-9o", cost_in: 2.5, cost_out: 10 }),
      ]),
      provider("deepseek", [
        model({
          id: "deepseek-flash",
          name: "DeepSeek V9.1 Flash 1017",
          cost_in: 0.15,
          cost_out: 0.6,
        }),
      ]),
      // Mistral hosts the hyphen respelling; it is not Mistral's model.
      provider("mistral", [
        model({ id: "deepseek-v9-1-flash-1017", cost_in: 0.3, cost_out: 1.2 }),
        model({ id: "acme-v2-1", cost_in: 0.3, cost_out: 1.2 }),
      ]),
      provider("router-1", [
        model({ id: "openai/gpt-9o-2099-05-13", cost_in: 5, cost_out: 15 }),
        model({ id: "deepseek-v9.1-flash-1017", cost_in: 0.2, cost_out: 1 }),
        model({ id: "acme-v2.1", cost_in: 0.2, cost_out: 1 }),
      ]),
      provider("router-2", [
        model({ id: "openai/gpt-9o-2099-05-13", cost_in: 5.3, cost_out: 16 }),
        model({ id: "deepseek-v9.1-flash-1017", cost_in: 0.4, cost_out: 2 }),
        model({ id: "acme-v2.1", cost_in: 0.4, cost_out: 2 }),
      ]),
    ])
    // Disagreeing dated listings never fall back to the undated maker price.
    expect(resolveRate(loose, "gpt-9o-2099-05-13")).toBeNull()
    // A host's respelling never settles disagreeing exact listings...
    expect(resolveRate(loose, "acme-v2.1")).toBeNull()
    // ...but the maker's own display name equal to the id does.
    expect(resolveRate(loose, "deepseek-v9.1-flash-1017")?.providerId).toBe(
      "deepseek"
    )
  })

  it("reaches an exact Vertex @date snapshot behind a context-window tag", () => {
    const vertex = buildRateIndex([
      provider("anthropic", [
        model({ id: "claude-x-5", cost_in: 3 }),
        model({ id: "claude-x-5-20990101", cost_in: 3.5 }),
      ]),
    ])
    expect(resolveRate(vertex, "claude-x-5@20990101[1m]")?.input).toBe(3.5)
  })

  it("matches open-mistral models and mixed-case maker provider ids", () => {
    const mixed = buildRateIndex([
      provider("azure", [
        model({ id: "open-mistral-nemo", cost_in: 0.4, cost_out: 0.4 }),
      ]),
      provider("mistral", [
        model({ id: "open-mistral-nemo", cost_in: 0.15, cost_out: 0.15 }),
      ]),
      provider("reseller", [
        model({ id: "claude-z", cost_in: 9, cost_out: 45 }),
      ]),
      provider("Anthropic", [
        model({ id: "claude-z", cost_in: 3, cost_out: 15 }),
      ]),
    ])
    expect(resolveRate(mixed, "open-mistral-nemo")?.providerId).toBe("mistral")
    expect(resolveRate(mixed, "claude-z")?.providerId).toBe("Anthropic")
  })
})
