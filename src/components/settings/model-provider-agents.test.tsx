import {
  render,
  renderHook,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  agents: vi.fn(),
  kinds: vi.fn(),
  add: vi.fn(),
  models: vi.fn(),
  updateSource: vi.fn(),
  success: vi.fn(),
}))

vi.mock("@/hooks/use-acp-agents", () => ({ useAcpAgents: h.agents }))
vi.mock("@/stores/sources-store", () => ({
  refreshSources: async () => {},
  useSources: () => ({ kinds: h.kinds() }),
  useSourcesStore: { getState: () => ({ kinds: h.kinds() }) },
}))
vi.mock("@/lib/api", () => ({ listProviderModels: h.models }))
vi.mock("@/lib/api/sources", () => ({
  addProviderSource: h.add,
  updateSource: h.updateSource,
}))
vi.mock("sonner", () => ({ toast: { success: h.success } }))

import { modelValueFor } from "@/components/settings/agents/sources/source-models"
import enMessages from "@/i18n/messages/en.json"
import { DEFAULT_SOURCE_POLICY } from "@/lib/agent-contract"
import type { ModelProviderInfo, ProviderEndpoint } from "@/lib/types"

import {
  ProviderAgentsDialog,
  agentsServedBy,
  kindsOf,
  providerTargets,
  targetsOf,
  useProviderAgents,
  type ProviderAgent,
} from "./model-provider-agents"

const CLAUDE: ProviderAgent = {
  kind: "claude_code",
  protocols: ["anthropic_messages"],
}
const ANTIGRAVITY: ProviderAgent = {
  kind: "antigravity",
  protocols: ["openai_chat", "gemini"],
}
const ANTHROPIC: ProviderEndpoint = {
  protocol: "anthropic_messages",
  baseUrl: "https://relay.example/claude",
}
const CHAT: ProviderEndpoint = {
  protocol: "openai_chat",
  baseUrl: "https://relay.example/v1",
}
const GEMINI: ProviderEndpoint = {
  protocol: "gemini",
  baseUrl: "https://relay.example",
}

const RELAY: ModelProviderInfo = {
  id: 3,
  uid: "u3",
  name: "Relay",
  has_key: true,
  key_hint: "a1b2",
  no_key: false,
  endpoints: [ANTHROPIC, GEMINI, CHAT],
  models: [],
  preset_id: null,
  sources: [
    {
      instance: "claude_code@relay",
      name: "",
      protocol: "anthropic_messages",
    },
  ],
  created_at: "",
  updated_at: "",
}

beforeEach(() => {
  vi.clearAllMocks()
  h.agents.mockReturnValue({
    agents: [
      { agent_type: "claude_code", enabled: true },
      { agent_type: "codex", enabled: false },
      { agent_type: "antigravity", enabled: true },
      { agent_type: "cursor", enabled: true },
    ],
    fresh: true,
  })
  h.kinds.mockReturnValue([
    { kind: "claude_code", add: { protocols: CLAUDE.protocols } },
    { kind: "codex", add: { protocols: ["openai_responses"] } },
    { kind: "cursor", add: {} },
    { kind: "antigravity", add: { protocols: ANTIGRAVITY.protocols } },
  ])
  h.add.mockResolvedValue([])
  h.models.mockRejectedValue(new Error("no such page"))
})

describe("which agents a provider can be used for", () => {
  it("offers the ones turned on that take providers, once both are known", () => {
    const { result, rerender } = renderHook(() => useProviderAgents())
    expect(result.current).toEqual([CLAUDE, ANTIGRAVITY])
    h.kinds.mockReturnValue(null)
    rerender()
    expect(result.current).toBeNull()
  })

  it("matches them by the formats the provider serves", () => {
    const agents = [CLAUDE, ANTIGRAVITY]
    expect(agentsServedBy(agents, [GEMINI])).toEqual([ANTIGRAVITY])
    expect(agentsServedBy(agents, [])).toEqual([])
  })

  it("takes the format each prefers, whatever the provider lists first", () => {
    expect(
      providerTargets(
        [CLAUDE, ANTIGRAVITY],
        ["antigravity", "claude_code"],
        [GEMINI, CHAT]
      )
    ).toEqual([{ kind: "antigravity", protocol: "openai_chat" }])
  })

  it("names a model only where the agent's own aren't listed", () => {
    const deepseek: ProviderAgent = {
      kind: "deepseek",
      protocols: ["anthropic_messages"],
    }
    const targets = (ids: string[], named?: string) =>
      targetsOf(
        [CLAUDE, deepseek],
        ["claude_code", "deepseek"],
        [ANTHROPIC],
        ids,
        named
      ).map(({ kind, model }) => [kind, model])
    expect(targets(["claude-opus-5", "glm-5.2"])).toEqual([
      ["claude_code", undefined],
      ["deepseek", "claude-opus-5"],
    ])
    // Each agent by itself, and with the model picked for the first of them.
    expect(
      targets(["deepseek-v4", "deepseek-v4-lite"], "deepseek-v4-lite")
    ).toEqual([
      ["claude_code", modelValueFor("claude_code", "deepseek-v4-lite")],
      ["deepseek", undefined],
    ])
    // Nothing known about its models: only what was picked can be told.
    expect(targets([])).toEqual([
      ["claude_code", undefined],
      ["deepseek", undefined],
    ])
    expect(targets([], "glm-5.2")).toEqual([
      ["claude_code", modelValueFor("claude_code", "glm-5.2")],
      ["deepseek", "glm-5.2"],
    ])
  })

  it("counts an agent once however many of its connections use it", () => {
    expect(
      kindsOf([
        { instance: "codex@work" },
        { instance: "claude_code" },
        { instance: "codex@home" },
      ])
    ).toEqual(["codex", "claude_code"])
  })
})

describe("ProviderAgentsDialog", () => {
  function renderDialog() {
    const onOpenChange = vi.fn()
    const onAdded = vi.fn()
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <ProviderAgentsDialog
          provider={RELAY}
          open
          onOpenChange={onOpenChange}
          onAdded={onAdded}
        />
      </NextIntlClientProvider>
    )
    return {
      dialog: within(screen.getByRole("dialog", { name: "Use “Relay” for" })),
      onAdded,
      onOpenChange,
      user: userEvent.setup(),
    }
  }

  it("adds a connection for each agent ticked", async () => {
    const { dialog, onAdded, onOpenChange, user } = renderDialog()
    // Taken away on the agent's own page, not here.
    const claude = dialog.getByRole("checkbox", { name: /Claude Code/ })
    expect(claude).toBeChecked()
    expect(claude).toBeDisabled()
    expect(dialog.queryByRole("checkbox", { name: /Codex/ })).toBeNull()
    expect(dialog.getByRole("button", { name: "Add" })).toBeDisabled()

    await user.click(dialog.getByRole("checkbox", { name: /Antigravity/ }))
    await user.click(dialog.getByRole("button", { name: "Add" }))
    await waitFor(() => expect(onAdded).toHaveBeenCalledTimes(1))
    expect(h.add).toHaveBeenCalledWith({
      providerId: 3,
      targets: [{ kind: "antigravity", protocol: "openai_chat" }],
    })
    expect(onOpenChange).toHaveBeenCalledWith(false)
    expect(h.success).toHaveBeenCalledWith(
      "“Relay” is now available to Google Antigravity."
    )
  })

  it("asks the service for its models where the provider is kept with none", async () => {
    h.models.mockResolvedValue({ url: "", models: [{ id: "glm-5.2" }] })
    const { dialog, onAdded, user } = renderDialog()
    await user.click(dialog.getByRole("checkbox", { name: /Antigravity/ }))
    await user.click(dialog.getByRole("button", { name: "Add" }))
    await waitFor(() => expect(onAdded).toHaveBeenCalledTimes(1))
    expect(h.models).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({
        baseUrl: ANTHROPIC.baseUrl,
        keySource: { kind: "provider", providerId: 3, apiKey: "" },
      })
    )
    const model = modelValueFor("antigravity", "glm-5.2")
    expect(h.add).toHaveBeenCalledWith({
      providerId: 3,
      targets: [{ kind: "antigravity", protocol: "openai_chat", model }],
    })
  })

  it("asks for the model of an agent that has to be told one", async () => {
    h.agents.mockReturnValue({
      agents: [
        { agent_type: "antigravity", enabled: true },
        { agent_type: "kimi_code", enabled: true },
      ],
      fresh: true,
    })
    h.kinds.mockReturnValue([
      { kind: "antigravity", add: { protocols: ANTIGRAVITY.protocols } },
      { kind: "kimi_code", add: { protocols: ["openai_chat"] } },
    ])
    const { dialog, onAdded, user } = renderDialog()
    const model = () => dialog.queryByRole("textbox", { name: "Model" })
    const add = dialog.getByRole("button", { name: "Add" })
    await user.click(dialog.getByRole("checkbox", { name: /Antigravity/ }))
    expect(model()).toBeNull()
    await user.click(dialog.getByRole("checkbox", { name: /Kimi Code/ }))
    expect(model()).toHaveValue("")

    // The service doesn't say what it has.
    await user.click(add)
    await waitFor(() => expect(model()).toHaveFocus())
    expect(add).toBeDisabled()
    expect(h.add).not.toHaveBeenCalled()

    await user.type(model()!, "kimi-k3")
    await user.click(add)
    await waitFor(() => expect(onAdded).toHaveBeenCalledTimes(1))
    const protocol = "openai_chat"
    expect(h.add).toHaveBeenCalledExactlyOnceWith({
      providerId: 3,
      targets: [
        {
          kind: "antigravity",
          protocol,
          model: modelValueFor("antigravity", "kimi-k3"),
        },
        { kind: "kimi_code", protocol, model: "kimi-k3" },
      ],
    })
  })

  it("asks whether it may be used by itself where it is the second one", async () => {
    const relay = {
      id: "antigravity@relay",
      source_type: "provider",
      provider: { id: 3, name: "Relay" },
    }
    h.add.mockImplementation(async () => {
      h.kinds.mockReturnValue([
        {
          kind: "antigravity",
          policy: DEFAULT_SOURCE_POLICY,
          sources: [{ id: "antigravity", source_type: "own" }, relay],
          add: { protocols: ANTIGRAVITY.protocols },
        },
      ])
      return [relay]
    })
    const { dialog, onAdded, onOpenChange, user } = renderDialog()
    await user.click(dialog.getByRole("checkbox", { name: /Antigravity/ }))
    await user.click(dialog.getByRole("button", { name: "Add" }))
    const question = within(
      await screen.findByRole("dialog", { name: "“Relay” was added" })
    )
    expect(question.getByRole("listitem")).toHaveTextContent(
      "Google Antigravity"
    )
    expect(onAdded).toHaveBeenCalledTimes(1)
    expect(onOpenChange).not.toHaveBeenCalled()
    await user.click(question.getByRole("button", { name: "Ask me each time" }))
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false))
    expect(h.updateSource).toHaveBeenCalledExactlyOnceWith(relay.id, {
      autoUse: false,
    })
  })

  it("stays with the reason when that failed", async () => {
    h.add.mockRejectedValue(new Error("disk full"))
    const { dialog, onAdded, onOpenChange, user } = renderDialog()
    await user.click(dialog.getByRole("checkbox", { name: /Antigravity/ }))
    await user.click(dialog.getByRole("button", { name: "Add" }))
    expect(await dialog.findByText("disk full")).toBeVisible()
    expect(dialog.getByRole("button", { name: "Add" })).toBeEnabled()
    expect(onAdded).not.toHaveBeenCalled()
    expect(onOpenChange).not.toHaveBeenCalled()
  })
})
