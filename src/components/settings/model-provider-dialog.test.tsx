import { render, screen, waitFor } from "@testing-library/react"
import userEvent, { type UserEvent } from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  list: vi.fn(),
  create: vi.fn(),
  update: vi.fn(),
  add: vi.fn(),
  updateSource: vi.fn(),
  setPolicy: vi.fn(),
  refresh: vi.fn(),
  kinds: vi.fn(),
  success: vi.fn(),
}))

vi.mock("@/lib/api/model-providers", () => ({
  listModelProviders: h.list,
  createModelProvider: h.create,
  updateModelProvider: h.update,
  revealModelProviderKey: vi.fn(),
  testModelProvider: vi.fn(),
}))
vi.mock("@/lib/api/sources", () => ({
  addProviderSource: h.add,
  setSourcePolicy: h.setPolicy,
  updateSource: h.updateSource,
}))
vi.mock("@/lib/api", () => ({ listProviderModels: vi.fn() }))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({
    agents: [
      { agent_type: "claude_code", enabled: true },
      { agent_type: "codex", enabled: true },
      { agent_type: "kimi_code", enabled: true },
    ],
    fresh: true,
  }),
}))
vi.mock("@/stores/sources-store", () => ({
  refreshSources: h.refresh,
  useSources: () => ({ kinds: h.kinds() }),
  useSourcesStore: { getState: () => ({ kinds: h.kinds() }) },
}))
vi.mock("sonner", () => ({ toast: { success: h.success, info: vi.fn() } }))

import enMessages from "@/i18n/messages/en.json"
import {
  DEFAULT_SOURCE_POLICY,
  type KindSources,
  type SourceSummary,
} from "@/lib/agent-contract"
import type { ModelProviderInfo } from "@/lib/types"

import { ModelProviderDialog } from "./model-provider-dialog"

const RELAY: ModelProviderInfo = {
  id: 3,
  uid: "u3",
  name: "Relay",
  has_key: true,
  key_hint: "a1b2",
  no_key: false,
  endpoints: [
    { protocol: "anthropic_messages", baseUrl: "https://relay.example/claude" },
    { protocol: "openai_responses", baseUrl: "https://relay.example/v1" },
  ],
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

/** Goes on with an address of the user's own. */
async function chooseCustom(user: UserEvent) {
  await user.click(screen.getByRole("combobox", { name: "Provider" }))
  await user.click(await screen.findByRole("option", { name: "Custom" }))
}

/** What the two agents run on. */
function agentsWith(
  claude: SourceSummary[] = [],
  codex: SourceSummary[] = []
): KindSources[] {
  const rest = {
    policy: DEFAULT_SOURCE_POLICY,
    next: { type: "unknown" as const },
  }
  return [
    {
      ...rest,
      kind: "claude_code",
      sources: claude,
      add: { protocols: ["anthropic_messages"] },
    },
    {
      ...rest,
      kind: "codex",
      sources: codex,
      add: { protocols: ["openai_responses"] },
    },
  ]
}

function renderDialog(provider: ModelProviderInfo | null = null) {
  const onSaved = vi.fn()
  const onOpenChange = vi.fn()
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ModelProviderDialog
        provider={provider}
        open
        onOpenChange={onOpenChange}
        onSaved={onSaved}
      />
    </NextIntlClientProvider>
  )
  return { onSaved, onOpenChange, user: userEvent.setup() }
}

beforeEach(() => {
  vi.clearAllMocks()
  h.list.mockResolvedValue([RELAY])
  h.kinds.mockReturnValue(agentsWith())
  h.refresh.mockResolvedValue(undefined)
  h.updateSource.mockResolvedValue(undefined)
  h.update.mockResolvedValue({
    provider: RELAY,
    updatedInTerminal: [],
    terminalWarnings: [],
  })
  h.setPolicy.mockResolvedValue(undefined)
  h.add.mockResolvedValue([])
})

describe("ModelProviderDialog", () => {
  it("adds a provider and uses it for the agents ticked", async () => {
    const made = { ...RELAY, id: 9, sources: [] }
    h.create.mockResolvedValue(made)
    const { onSaved, onOpenChange, user } = renderDialog()
    expect(
      screen.getByRole("dialog", { name: "New model provider" })
    ).toBeVisible()
    await chooseCustom(user)
    // No agent to offer before an address says who could use it.
    expect(screen.queryByRole("group", { name: "Use for" })).toBeNull()

    await user.type(screen.getByLabelText("Name"), "Relay")
    await user.type(screen.getByLabelText("API Key"), "sk-relay")
    await user.type(
      screen.getByLabelText("Base URL"),
      "https://relay.example/claude"
    )
    expect(screen.queryByRole("checkbox", { name: /Codex/ })).toBeNull()
    await user.click(screen.getByRole("checkbox", { name: /Claude Code/ }))
    await user.click(screen.getByRole("button", { name: "Save" }))

    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false))
    expect(onSaved).toHaveBeenCalledWith(made)
    expect(h.add).toHaveBeenCalledWith({
      providerId: 9,
      targets: [{ kind: "claude_code", protocol: "anthropic_messages" }],
    })
    expect(h.success).toHaveBeenCalledWith("Provider created.")
  })

  it("edits one without touching the agents that use it", async () => {
    const { onOpenChange, user } = renderDialog(RELAY)
    expect(screen.getByRole("dialog", { name: "Edit Provider" })).toBeVisible()
    const claude = await screen.findByRole("checkbox", { name: /Claude Code/ })
    expect(claude).toBeChecked()
    expect(claude).toBeDisabled()
    expect(screen.getByRole("checkbox", { name: /Codex/ })).not.toBeChecked()

    await user.click(screen.getByRole("button", { name: "Save" }))
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false))
    expect(h.add).not.toHaveBeenCalled()
    expect(h.success).toHaveBeenCalledWith("Provider updated.")
  })

  it("edits what is stored now, not what the page read before", async () => {
    // A key was entered in another window since.
    const before = { ...RELAY, has_key: false, key_hint: null, no_key: true }
    const { user } = renderDialog(before)
    await user.type(await screen.findByLabelText("Name"), " 2")
    expect(screen.getByLabelText("API Key")).toBeEnabled()
    await user.click(screen.getByRole("button", { name: "Save" }))
    await waitFor(() =>
      expect(h.update).toHaveBeenCalledExactlyOnceWith({
        id: 3,
        name: "Relay 2",
      })
    )
  })

  it("can't be edited before it was read, nor once it is gone", async () => {
    h.list.mockRejectedValueOnce(new Error("no answer")).mockResolvedValue([])
    const { user } = renderDialog(RELAY)
    expect(await screen.findByText("no answer")).toBeVisible()
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull()
    await user.click(screen.getByRole("button", { name: "Try again" }))
    expect(
      await screen.findByText("This provider has been deleted.")
    ).toBeVisible()
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull()
  })

  it("asks once about the agents it became the second connection of", async () => {
    const made = { ...RELAY, id: 9, sources: [] }
    h.create.mockResolvedValue(made)
    const login = (id: string): SourceSummary => ({ id, source_type: "login" })
    const added = (id: string): SourceSummary => ({
      id,
      source_type: "provider",
      provider: { id: 9, name: "Relay" },
    })
    const claude = added("claude_code@relay")
    const codex = added("codex@relay")
    h.add.mockImplementation(async () => {
      h.kinds.mockReturnValue(
        agentsWith([login("claude_code@work"), claude], [login("codex"), codex])
      )
      return [claude, codex]
    })
    const { onOpenChange, user } = renderDialog()
    await chooseCustom(user)
    await user.type(screen.getByLabelText("Name"), "Relay")
    await user.type(screen.getByLabelText("API Key"), "sk-relay")
    await user.type(
      screen.getByLabelText("Base URL"),
      "https://relay.example/claude"
    )
    await user.click(screen.getByRole("button", { name: "Add endpoint" }))
    await user.click(
      screen.getAllByRole("combobox", { name: "Message format" })[1]
    )
    await user.click(
      await screen.findByRole("option", { name: "OpenAI Responses" })
    )
    await user.type(
      screen.getAllByLabelText("Base URL")[1],
      "https://relay.example/v1"
    )
    await user.click(screen.getByRole("checkbox", { name: /Claude Code/ }))
    await user.click(screen.getByRole("checkbox", { name: /Codex/ }))
    await user.click(screen.getByRole("button", { name: "Save" }))

    expect(
      await screen.findByRole("dialog", { name: "“Relay” was added" })
    ).toBeVisible()
    const named = screen.getAllByRole("listitem")
    expect(named).toHaveLength(2)
    expect(named[0]).toHaveTextContent("Claude Code")
    expect(named[1]).toHaveTextContent("Codex")
    expect(onOpenChange).not.toHaveBeenCalled()

    await user.click(screen.getByRole("button", { name: "Yes" }))
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false))
    expect(h.updateSource.mock.calls).toEqual([
      [claude.id, { autoUse: true }],
      [codex.id, { autoUse: true }],
    ])
    const switches = { ...DEFAULT_SOURCE_POLICY, when_out: "switch_in_order" }
    expect(h.setPolicy.mock.calls).toEqual([
      ["claude_code", switches],
      ["codex", switches],
    ])
  })

  it("adds no agent that has to be told its model before there is one", async () => {
    h.kinds.mockReturnValue([
      ...agentsWith(),
      { ...agentsWith()[1], kind: "kimi_code" },
    ])
    const { onSaved, onOpenChange, user } = renderDialog(RELAY)
    await user.click(await screen.findByRole("checkbox", { name: /Kimi Code/ }))
    await user.click(screen.getByRole("button", { name: "Save" }))
    expect(
      await screen.findByText(/^Kimi Code's own models aren't offered here/)
    ).toBeVisible()
    expect(onSaved).toHaveBeenCalledWith(RELAY)
    expect(h.add).not.toHaveBeenCalled()

    // One is on the provider's list now.
    h.update.mockResolvedValue({
      provider: { ...RELAY, models: [{ id: "kimi-k3" }] },
      updatedInTerminal: [],
      terminalWarnings: [],
    })
    await user.click(screen.getByRole("button", { name: "Save" }))
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false))
    expect(h.add).toHaveBeenCalledExactlyOnceWith({
      providerId: 3,
      targets: [
        { kind: "kimi_code", protocol: "openai_responses", model: "kimi-k3" },
      ],
    })
  })

  it("stays open when an agent couldn't be given it, and tries that again", async () => {
    h.add.mockRejectedValueOnce(new Error("Codex is busy"))
    const { onSaved, onOpenChange, user } = renderDialog(RELAY)
    await user.click(await screen.findByRole("checkbox", { name: /Codex/ }))
    await user.click(screen.getByRole("button", { name: "Save" }))
    expect(await screen.findByText("Codex is busy")).toBeVisible()
    // The edit itself is stored.
    expect(onSaved).toHaveBeenCalledWith(RELAY)
    expect(onOpenChange).not.toHaveBeenCalled()

    await user.click(screen.getByRole("button", { name: "Save" }))
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false))
    expect(h.add).toHaveBeenCalledTimes(2)
    expect(h.add).toHaveBeenLastCalledWith({
      providerId: 3,
      targets: [{ kind: "codex", protocol: "openai_responses" }],
    })
  })
})
