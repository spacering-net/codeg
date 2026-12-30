import { describe, expect, it } from "vitest"

import { PROVIDER_PRESETS, findPreset } from "./provider-presets"

const MESSAGES = "anthropic_messages"
const RESPONSES = "openai_responses"
const CHAT = "openai_chat"
const ALL = [MESSAGES, RESPONSES, CHAT]

const isLocal = (id: string) => findPreset(id)?.region === "local"

describe("the presets", () => {
  it("can be told apart, by id and by what the list shows", () => {
    const ids = PROVIDER_PRESETS.map(({ id }) => id)
    expect(new Set(ids).size).toBe(ids.length)
    const labels = PROVIDER_PRESETS.map(({ name, region }) =>
      JSON.stringify([name, region])
    )
    expect(new Set(labels).size).toBe(labels.length)
  })

  it("have addresses an agent can join its paths to", () => {
    for (const { id, endpoints } of PROVIDER_PRESETS) {
      for (const { baseUrl } of endpoints) {
        const { protocol, hostname, search, hash } = new URL(baseUrl)
        expect(baseUrl, id).not.toMatch(/\/$/)
        expect(search + hash, id).toBe("")
        // Only what stays on this computer goes without encryption.
        expect(protocol, id).toBe(isLocal(id) ? "http:" : "https:")
        expect(hostname === "127.0.0.1", id).toBe(isLocal(id))
      }
    }
  })

  it("say where the key is, except for what takes none", () => {
    for (const { id, keysUrl } of PROVIDER_PRESETS) {
      if (isLocal(id)) expect(keysUrl, id).toBeUndefined()
      else expect(new URL(keysUrl ?? "").protocol, id).toBe("https:")
    }
  })

  it("say of a plan that it is one", () => {
    const plans = PROVIDER_PRESETS.filter(({ name }) => / Plan$/.test(name))
    expect(plans.length).toBeGreaterThan(0)
    for (const { id, billing } of plans) expect(billing, id).toBe("plan")
  })

  // Two with the same address would be one service under two names.
  it("share an address only where a vendor's plan has none of its own", () => {
    const users = new Map<string, string[]>()
    for (const { id, endpoints } of PROVIDER_PRESETS) {
      for (const { protocol, baseUrl } of endpoints) {
        const address = `${protocol} ${baseUrl}`
        users.set(address, [...(users.get(address) ?? []), id])
      }
    }
    const shared = [...users].filter(([, ids]) => ids.length > 1)
    expect(Object.fromEntries(shared)).toEqual({
      [`${MESSAGES} https://open.bigmodel.cn/api/anthropic`]: [
        "zhipu",
        "zhipu-coding-plan",
      ],
      [`${RESPONSES} https://open.bigmodel.cn/api/v1`]: [
        "zhipu",
        "zhipu-coding-plan",
      ],
      [`${MESSAGES} https://api.z.ai/api/anthropic`]: [
        "zai",
        "zai-coding-plan",
      ],
      [`${RESPONSES} https://api.z.ai/api/v1`]: ["zai", "zai-coding-plan"],
    })
  })

  it("list each format a vendor serves once", () => {
    const formats = PROVIDER_PRESETS.map(({ id, endpoints }) => [
      id,
      endpoints.map(({ protocol }) => protocol),
    ])
    expect(Object.fromEntries(formats)).toEqual({
      anthropic: [MESSAGES],
      openai: [RESPONSES, CHAT],
      gemini: ["gemini", CHAT],
      xai: [RESPONSES, CHAT],
      mistral: [RESPONSES, CHAT],
      deepseek: ALL,
      "moonshot-cn": ALL,
      moonshot: ALL,
      "kimi-code-cn": ALL,
      "kimi-code": ALL,
      zhipu: ALL,
      "zhipu-coding-plan": ALL,
      zai: ALL,
      "zai-coding-plan": ALL,
      bailian: ALL,
      "bailian-coding-plan": [MESSAGES, CHAT],
      qwen: ALL,
      "qwen-coding-plan": [MESSAGES, CHAT],
      "minimax-cn": ALL,
      minimax: ALL,
      "volcengine-ark": ALL,
      "volcengine-ark-coding-plan": ALL,
      "xiaomi-mimo": ALL,
      "xiaomi-mimo-token-plan-cn": ALL,
      "xiaomi-mimo-token-plan-sgp": ALL,
      "xiaomi-mimo-token-plan-ams": ALL,
      openrouter: ALL,
      "siliconflow-cn": [MESSAGES, CHAT],
      siliconflow: [MESSAGES, CHAT],
      modelscope: [MESSAGES, CHAT],
      groq: [CHAT],
      together: [MESSAGES, CHAT],
      fireworks: ALL,
      ollama: ALL,
      lmstudio: ALL,
    })
  })
})
