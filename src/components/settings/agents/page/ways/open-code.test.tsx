import { fireEvent, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { beforeEach, describe, expect, it, vi } from "vitest"

import {
  listProviderModels,
  opencodeConnectKey,
  opencodeDisconnectProvider,
  opencodeListIntegrations,
  opencodeProviderCatalog,
} from "@/lib/api"
import type {
  AcpAgentInfo,
  OpenCodeConnection,
  OpenCodeIntegration,
} from "@/lib/types"

import {
  agentInfo,
  agentPage,
  configWritten,
  showSection,
} from "../test-fixtures"
import type { AgentPage } from "../use-agents"
import { OpenCodeWay } from "./open-code"

vi.mock("@/lib/api", async (orig) => ({
  ...(await orig<typeof import("@/lib/api")>()),
  listProviderModels: vi.fn(),
  opencodeConnectKey: vi.fn(),
  opencodeDisconnectProvider: vi.fn(),
  opencodeListIntegrations: vi.fn(),
  opencodeProviderCatalog: vi.fn(),
}))
vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }))

const MODELS = {
  "glm-5.2": { name: "GLM", limit: { context: 128000, output: 8192 } },
  old: { name: "old" },
}
const NATIVE = {
  providers: {
    relay: {
      package: "aisdk:@ai-sdk/openai-compatible",
      name: "Relay",
      settings: { baseURL: "https://relay.test/v1" },
      models: MODELS,
    },
  },
}
const LEGACY = {
  provider: {
    relay: {
      npm: "@ai-sdk/openai-compatible",
      name: "Relay",
      options: { baseURL: "https://relay.test/v1" },
      models: MODELS,
    },
  },
}

const stored: OpenCodeConnection = {
  type: "credential",
  id: "cred_1",
  method: "key",
  active: true,
}
const variable: OpenCodeConnection = {
  type: "env",
  name: "OPENAI_API_KEY",
  active: true,
}

const integration = (
  id: string,
  name: string,
  connections: OpenCodeConnection[]
): OpenCodeIntegration => ({
  id,
  name,
  methods: [{ type: "key", label: "API key" }],
  connections,
})

function open(config: unknown, more: Partial<AcpAgentInfo> = {}) {
  const page: AgentPage = agentPage(
    agentInfo({
      agent_type: "open_code",
      name: "OpenCode",
      config_json: JSON.stringify(config),
      ...more,
    })
  )
  showSection(page, <OpenCodeWay onClose={() => {}} />)
  /** The config as it was last written. */
  const written = () => {
    const last = vi.mocked(page.writeConfig).mock.calls.length - 1
    return JSON.parse(configWritten(page, last)?.params?.config_json ?? "")
  }
  return { page, written }
}

const row = async (name: string) =>
  within((await screen.findByText(name)).closest("li")!)

beforeEach(() => {
  vi.clearAllMocks()
  vi.spyOn(console, "error").mockImplementation(() => {})
  vi.mocked(opencodeProviderCatalog).mockResolvedValue([
    {
      id: "openai",
      name: "OpenAI",
      npm: "@ai-sdk/openai",
      env: ["OPENAI_API_KEY"],
      doc: null,
      auth_kind: "api",
      models: [],
    },
  ])
  vi.mocked(opencodeListIntegrations).mockResolvedValue([
    integration("relay", "Relay", [stored]),
    integration("openai", "OpenAI", [stored, variable]),
  ])
})

describe("a provider of the user's own", () => {
  it.each([
    ["OpenCode 2's", NATIVE, "providers"],
    ["a 1.x", LEGACY, "provider"],
  ] as const)(
    "takes its models from the provider's list, in %s block",
    async (_, config, key) => {
      vi.mocked(listProviderModels).mockResolvedValue({
        url: "https://relay.test/v1/models",
        models: [{ id: "glm-5.2" }, { id: "kimi-k3" }],
      })
      const { page, written } = open(config)
      const user = userEvent.setup()
      const relay = await row("Relay")
      expect(relay.getByText("2 models")).toBeInTheDocument()
      expect(
        await relay.findByText("Key stored in OpenCode")
      ).toBeInTheDocument()

      await user.click(relay.getByRole("button", { name: "Edit" }))
      const block = await screen.findByRole("dialog", { name: "relay" })
      await user.click(
        within(block).getByRole("button", { name: "Choose models…" })
      )
      // OpenCode keeps the key: it is read there.
      await waitFor(() =>
        expect(listProviderModels).toHaveBeenCalledWith({
          protocol: "openai",
          baseUrl: "https://relay.test/v1",
          keySource: { kind: "opencodeCredential", integrationId: "relay" },
          keyHeader: null,
        })
      )
      const picker = await screen.findByRole("dialog", {
        name: "Choose models",
      })
      for (const id of ["kimi-k3", "old"]) {
        const model = (await within(picker).findByText(id)).closest("label")!
        await user.click(within(model).getByRole("checkbox"))
      }
      await user.click(
        within(picker).getByRole("button", { name: "Use 2 models" })
      )
      await user.click(screen.getByRole("button", { name: "Save" }))

      await waitFor(() => expect(page.writeConfig).toHaveBeenCalled())
      expect(Object.keys(written())).toEqual([key])
      expect(written()[key].relay).toEqual({
        ...(config as Record<string, { relay: object }>)[key].relay,
        models: {
          "glm-5.2": MODELS["glm-5.2"],
          "kimi-k3": { name: "kimi-k3" },
        },
      })
    }
  )

  it("is switched off in the config, its key and block kept", async () => {
    const { written } = open(NATIVE)
    fireEvent.click(
      await screen.findByRole("switch", { name: "relay enabled state" })
    )
    await waitFor(() =>
      expect(written()).toEqual({
        ...NATIVE,
        policies: [
          { action: "provider.use", resource: "relay", effect: "deny" },
        ],
      })
    )
    expect(opencodeDisconnectProvider).not.toHaveBeenCalled()
  })

  it("goes with its key, and stays whole when that fails", async () => {
    vi.mocked(opencodeDisconnectProvider).mockRejectedValueOnce(
      new Error("store locked")
    )
    const { page, written } = open(NATIVE)
    const relay = await row("Relay")
    await relay.findByText("Key stored in OpenCode")
    fireEvent.click(relay.getByRole("button", { name: "Delete" }))
    const confirm = await screen.findByRole("button", {
      name: "Confirm Delete",
    })
    fireEvent.click(confirm)
    expect(await screen.findByText("store locked")).toBeInTheDocument()
    expect(page.writeConfig).not.toHaveBeenCalled()

    vi.mocked(opencodeDisconnectProvider).mockResolvedValue({
      integrations: [],
      stale_sessions: 1,
    })
    fireEvent.click(confirm)
    await waitFor(() => expect(page.writeConfig).toHaveBeenCalled())
    expect(opencodeDisconnectProvider).toHaveBeenLastCalledWith("relay")
    expect(written().providers).toBeUndefined()
  })

  it("is declared before its key is stored: OpenCode has to know it", async () => {
    const order: string[] = []
    const { page, written } = open({})
    vi.mocked(page.writeConfig).mockImplementation(async () => {
      order.push("config")
    })
    vi.mocked(opencodeConnectKey).mockImplementation(async () => {
      order.push("key")
      return { integrations: [], stale_sessions: 0 }
    })
    const button = await screen.findByRole("button", {
      name: "Add custom provider",
    })
    // Its id must not be one of the catalog's, which is still being read.
    await waitFor(() => expect(button).toBeEnabled())
    fireEvent.click(button)
    const add = within(
      await screen.findByRole("dialog", { name: "Add a custom provider" })
    )
    for (const [placeholder, value] of [
      ["my-provider", "mine"],
      ["https://api.example.com/v1", "https://mine.test/v1"],
      ["sk-...", "new-key"],
    ]) {
      fireEvent.change(add.getByPlaceholderText(placeholder), {
        target: { value },
      })
    }
    fireEvent.click(add.getByRole("button", { name: "Add provider" }))
    await waitFor(() => expect(order).toEqual(["config", "key"]))
    expect(Object.keys(written().providers)).toEqual(["mine"])
    expect(JSON.stringify(written())).not.toContain("new-key")
    expect(opencodeConnectKey).toHaveBeenCalledWith({
      integrationId: "mine",
      key: "new-key",
      replace: true,
    })
  })
})

describe("a provider OpenCode knows", () => {
  it.each([
    ["keeps its default model while a variable still reaches it", [variable]],
    ["takes its default model with it", []],
  ])("%s", async (_, left) => {
    vi.mocked(opencodeDisconnectProvider).mockResolvedValue({
      integrations: [integration("openai", "OpenAI", left)],
      stale_sessions: 0,
    })
    const { page, written } = open({ model: "openai/gpt-6.3" })
    fireEvent.click(
      (await row("OpenAI")).getByRole("button", { name: "Disconnect" })
    )
    if (left.length > 0) {
      expect(await screen.findByText("Env: OPENAI_API_KEY")).toBeInTheDocument()
      expect(page.writeConfig).not.toHaveBeenCalled()
    } else {
      await waitFor(() => expect(page.writeConfig).toHaveBeenCalled())
      expect(written()).toEqual({})
      expect(screen.queryByText("OpenAI")).toBeNull()
    }
  })
})

it("asks for OpenCode itself first: it keeps the keys", async () => {
  open(NATIVE, { installed_version: null })
  expect(
    await screen.findByText(
      "Install OpenCode first: provider keys are kept in its credential store."
    )
  ).toBeInTheDocument()
  expect(opencodeListIntegrations).not.toHaveBeenCalled()
  expect(
    (await row("Relay")).getByRole("button", { name: "Set API key" })
  ).toBeDisabled()
})
