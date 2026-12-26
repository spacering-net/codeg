import { beforeEach, describe, expect, it, vi } from "vitest"

import {
  createModelProvider,
  deleteModelProvider,
  getProviderDeleteImpact,
  listModelProviders,
  revealModelProviderKey,
  testModelProvider,
  updateModelProvider,
} from "./model-providers"

const { call } = vi.hoisted(() => ({ call: vi.fn() }))
vi.mock("@/lib/transport", () => ({
  getTransport: () => ({ call }),
}))

const ENDPOINT = {
  protocol: "openai_chat",
  baseUrl: "https://api.deepseek.com/v1",
} as const

describe("model provider calls", () => {
  beforeEach(() => call.mockReset().mockResolvedValue(undefined))

  it("sends every field of a new provider, the absent ones as nothing", async () => {
    await createModelProvider({
      name: "DeepSeek",
      apiKey: "sk-1",
      endpoints: [ENDPOINT],
    })
    expect(call).toHaveBeenCalledWith("create_model_provider", {
      input: {
        name: "DeepSeek",
        apiKey: "sk-1",
        endpoints: [ENDPOINT],
        models: [],
        presetId: null,
        billing: null,
        noKey: false,
      },
    })
  })

  it("sends an edit as it is: an absent field stays absent", async () => {
    await updateModelProvider({ id: 3, name: "Work", billing: null })
    expect(call.mock.calls[0][0]).toBe("update_model_provider")
    expect(call.mock.calls[0][1]).toStrictEqual({
      input: { id: 3, name: "Work", billing: null },
    })
  })

  it("tests an address with the typed key, or the stored one", async () => {
    await testModelProvider({ id: 3, endpoint: ENDPOINT })
    await testModelProvider({ endpoint: ENDPOINT, apiKey: "sk-1" })
    expect(call.mock.calls).toEqual([
      ["model_provider_test", { id: 3, endpoint: ENDPOINT, apiKey: null }],
      ["model_provider_test", { id: null, endpoint: ENDPOINT, apiKey: "sk-1" }],
    ])
  })

  it("asks about one provider by its id", async () => {
    await listModelProviders()
    await getProviderDeleteImpact(3)
    await revealModelProviderKey(3)
    await deleteModelProvider(3)
    expect(call.mock.calls).toEqual([
      ["list_model_providers"],
      ["model_provider_delete_impact", { id: 3 }],
      ["model_provider_reveal_key", { id: 3 }],
      ["delete_model_provider", { id: 3 }],
    ])
  })
})
