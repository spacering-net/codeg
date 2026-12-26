import { render, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type {
  AcpAgentInfo,
  AgentOptionsSnapshot,
  AgentType,
  CommitMessageSettings,
  FolderDetail,
  SessionConfigOptionInfo,
  SessionConfigSelectOptionInfo,
} from "@/lib/types"

const api = vi.hoisted(() => ({
  describeAgentOptions: vi.fn(),
  getCommitMessageSettings: vi.fn(),
  setCommitMessageSettings: vi.fn(),
  deleteCommitMessageSettings: vi.fn(),
  getPrTextSettings: vi.fn(),
  setPrTextSettings: vi.fn(),
  deletePrTextSettings: vi.fn(),
  listOpenFolderDetails: vi.fn(),
  getFolder: vi.fn(),
}))
vi.mock("@/lib/api", () => api)

// The sources the pickers offer: the agent's own settings unless a test says.
vi.mock("@/lib/api/sources", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/sources")>()),
  listSources: vi.fn(),
}))
vi.mock("@/lib/platform", async (orig) => ({
  ...(await orig<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))

const agents = vi.hoisted(() => ({ list: [] as unknown[] }))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({ agents: agents.list, fresh: true, refresh: () => {} }),
}))

// The commit window has no workspace loaded: the dialog asks for the folders.
vi.mock("@/stores/app-workspace-store", () => ({
  useAppWorkspaceStore: (select: (s: { folders: FolderDetail[] }) => unknown) =>
    select({ folders: [] }),
}))

vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }))

// Radix selects driven through several probe rounds.
vi.setConfig({ testTimeout: 20_000 })

import {
  testSource,
  testSources,
} from "@/components/agents/source-picker/test-fixtures"
import enMessages from "@/i18n/messages/en.json"
import { __resetAgentOptionsCacheForTests } from "@/components/automations/use-agent-options"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { listSources } from "@/lib/api/sources"
import { resetSourcesForTest } from "@/stores/sources-store"
import {
  CommitMessageSettingsDialog,
  PrTextSettingsDialog,
} from "./commit-message-settings-dialog"

const value = (v: string, name: string): SessionConfigSelectOptionInfo => ({
  value: v,
  name,
  description: null,
})

function select(
  id: string,
  current: string,
  values: SessionConfigSelectOptionInfo[]
): SessionConfigOptionInfo {
  return {
    id,
    name: id === "model" ? "Model" : id[0].toUpperCase() + id.slice(1),
    description: null,
    category: id === "model" ? "model" : null,
    kind: {
      type: "select",
      current_value: current,
      options: values,
      groups: [],
    },
  }
}

const EFFORTS: Record<string, SessionConfigSelectOptionInfo[]> = {
  "model-a": [value("low", "Low"), value("high", "High")],
  "model-b": [value("medium", "Medium"), value("max", "Max")],
}

/** An agent that lists `effort` per model and switches to the model asked
 *  for. */
function probe(
  _agent: AgentType,
  _dir: string | null,
  cfg: { model: string } | null
): Promise<AgentOptionsSnapshot> {
  const held = cfg?.model ?? "model-a"
  return Promise.resolve({
    modes: null,
    config_options: [
      select("model", held, [
        value("model-a", "Model A"),
        value("model-b", "Model B"),
      ]),
      select("effort", EFFORTS[held][0].value, EFFORTS[held]),
    ],
    available_commands: [],
    unapplied_config_ids: [],
  })
}

function agent(agentType: AgentType): AcpAgentInfo {
  return {
    agent_type: agentType,
    name: agentType,
    enabled: true,
    available: true,
    sort_order: 0,
  } as AcpAgentInfo
}

const FOLDER = {
  id: 7,
  name: "app",
  path: "/repo/app",
  kind: "regular",
} as FolderDetail

const EMPTY: CommitMessageSettings = {
  agent: null,
  instructions: "",
  auto_commit: false,
}

const ON_MODEL_B: CommitMessageSettings = {
  agent: {
    agent_type: "open_code",
    agent_instance: null,
    agent_options: {
      mode_id: null,
      config_values: { model: "model-b", effort: "max" },
    },
    label_snapshot: {
      agent: "OpenCode",
      mode: null,
      options: [
        { id: "model", kind: "select", name: "Model", value_label: "Model B" },
        { id: "effort", kind: "select", name: "Effort", value_label: "Max" },
      ],
    },
  },
  instructions: "Write in Chinese.",
  auto_commit: true,
}

/** Settings by scope: `null` is the global ones. */
function saved(byScope: Map<number | null, CommitMessageSettings | null>) {
  api.getCommitMessageSettings.mockImplementation((folderId: number | null) =>
    Promise.resolve(byScope.get(folderId) ?? (folderId === null ? EMPTY : null))
  )
}

function renderDialog(folderId: number | null) {
  const onOpenChange = vi.fn()
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <CommitMessageSettingsDialog
        open
        onOpenChange={onOpenChange}
        folderId={folderId}
      />
    </NextIntlClientProvider>
  )
  return { onOpenChange }
}

type User = ReturnType<typeof userEvent.setup>

const trigger = (label: string) => screen.getByRole("combobox", { name: label })

async function pick(user: User, label: string, option: string) {
  await user.click(trigger(label))
  const list = await screen.findByRole("listbox")
  await user.click(within(list).getByRole("option", { name: option }))
}

const saveButton = () => screen.getByRole("button", { name: "Save" })

const ONE = [testSources("open_code", [testSource("open_code")])]
const TWO = [
  testSources("open_code", [
    testSource("open_code"),
    testSource("open_code@work", "Work"),
  ]),
]

const onSource = (
  agent_instance: AgentInstanceId | null
): CommitMessageSettings => ({
  ...ON_MODEL_B,
  agent: { ...ON_MODEL_B.agent!, agent_instance },
})

beforeEach(() => {
  resetSourcesForTest()
  vi.mocked(listSources).mockReset().mockResolvedValue(ONE)
})

describe("CommitMessageSettingsDialog", () => {
  beforeEach(() => {
    __resetAgentOptionsCacheForTests()
    for (const fn of Object.values(api)) fn.mockReset()
    api.describeAgentOptions.mockImplementation(probe)
    api.setCommitMessageSettings.mockImplementation(
      (_folderId: number | null, settings: CommitMessageSettings) =>
        Promise.resolve(settings)
    )
    api.deleteCommitMessageSettings.mockResolvedValue(undefined)
    api.listOpenFolderDetails.mockResolvedValue([FOLDER])
    api.getFolder.mockResolvedValue(FOLDER)
    agents.list = [agent("open_code"), agent("codex")]
  })
  afterEach(() => {
    __resetAgentOptionsCacheForTests()
  })

  it("follows the session by default and saves the global settings", async () => {
    saved(new Map())
    const user = userEvent.setup()
    const { onOpenChange } = renderDialog(null)
    const pin = await screen.findByRole("switch", {
      name: "Use a specific agent",
    })
    await waitFor(() => expect(pin).toBeEnabled())
    expect(pin).not.toBeChecked()
    expect(screen.queryByRole("combobox", { name: "Agent" })).toBeNull()
    expect(api.describeAgentOptions).not.toHaveBeenCalled()

    await user.click(
      screen.getByRole("switch", { name: "Commit automatically" })
    )
    await user.type(screen.getByLabelText("Instructions"), "Write in Chinese.")
    await user.click(saveButton())

    expect(api.setCommitMessageSettings).toHaveBeenCalledWith(null, {
      agent: null,
      instructions: "Write in Chinese.",
      auto_commit: true,
    })
    expect(onOpenChange).toHaveBeenCalledWith(false)
  })

  it("asks for every option of a specific agent, the model first", async () => {
    saved(new Map())
    const user = userEvent.setup()
    renderDialog(null)
    const pin = await screen.findByRole("switch", {
      name: "Use a specific agent",
    })
    await waitFor(() => expect(pin).toBeEnabled())
    await user.click(pin)
    expect(trigger("Agent")).toHaveTextContent("Select an agent")

    // No agent yet: nothing to save.
    await user.click(saveButton())
    expect(screen.getByRole("alert")).toHaveTextContent(
      "Select an agent to see its options."
    )

    await pick(user, "Agent", "OpenCode")
    await waitFor(() => expect(trigger("Model")).toHaveTextContent("Select"))
    expect(screen.queryByRole("combobox", { name: "Effort" })).toBeNull()
    await user.click(saveButton())
    expect(screen.getByRole("alert")).toHaveTextContent(
      "1 option still to pick"
    )

    await pick(user, "Model", "Model B")
    await waitFor(() => expect(trigger("Effort")).toHaveTextContent("Select"))
    await user.click(saveButton())
    expect(screen.getByRole("alert")).toHaveTextContent(
      "1 option still to pick"
    )
    expect(api.setCommitMessageSettings).not.toHaveBeenCalled()

    await pick(user, "Effort", "Max")
    await user.click(saveButton())
    expect(api.setCommitMessageSettings).toHaveBeenCalledWith(null, {
      ...ON_MODEL_B,
      instructions: "",
      auto_commit: false,
    })
  })

  /** Shaped like goose (#1504): `provider` listed ahead of `model`, and the
   *  models re-listed for the provider picked. */
  it("offers the provider next to the model, and lists that provider's models", async () => {
    const MODELS: Record<string, SessionConfigSelectOptionInfo[]> = {
      llama_swap: [value("qwen4", "qwen4")],
      custom_deepseek: [
        value("deepseek-flash", "deepseek-flash"),
        value("deepseek-reasoner", "deepseek-reasoner"),
      ],
    }
    api.describeAgentOptions.mockImplementation(
      (
        _agent: AgentType,
        _dir: string | null,
        cfg: { provider?: string; model?: string } | null
      ): Promise<AgentOptionsSnapshot> => {
        const provider = cfg?.provider ?? "llama_swap"
        const models = MODELS[provider]
        const held = models.find((m) => m.value === cfg?.model) ?? models[0]
        return Promise.resolve({
          modes: null,
          config_options: [
            select("provider", provider, [
              value("llama_swap", "llama_swap"),
              value("custom_deepseek", "custom_deepseek"),
            ]),
            {
              ...select("mode", "auto", [
                value("auto", "Auto"),
                value("chat", "Chat"),
              ]),
              category: "mode",
            },
            select("model", held.value, models),
            select("thinking", "off", [value("off", "Off"), value("on", "On")]),
          ],
          available_commands: [],
          unapplied_config_ids:
            cfg?.model && held.value !== cfg.model ? ["model"] : [],
        })
      }
    )
    saved(new Map())
    const user = userEvent.setup()
    renderDialog(null)
    const pin = await screen.findByRole("switch", {
      name: "Use a specific agent",
    })
    await waitFor(() => expect(pin).toBeEnabled())
    await user.click(pin)
    await pick(user, "Agent", "OpenCode")

    // Before any model: the provider is offered above it, the rest is not.
    await waitFor(() => expect(trigger("Model")).toHaveTextContent("Select"))
    expect(trigger("Provider")).toHaveTextContent("Select")
    expect(
      trigger("Provider").compareDocumentPosition(trigger("Model")) &
        Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy()
    expect(screen.queryByRole("combobox", { name: "Mode" })).toBeNull()
    await user.click(trigger("Model"))
    expect(
      within(await screen.findByRole("listbox"))
        .getAllByRole("option")
        .map((o) => o.textContent)
    ).toEqual(["qwen4"])
    await user.keyboard("{Escape}")

    // Another provider re-lists the models.
    await pick(user, "Provider", "custom_deepseek")
    await waitFor(() =>
      expect(api.describeAgentOptions).toHaveBeenLastCalledWith(
        "open_code",
        null,
        { provider: "custom_deepseek" },
        null,
        false
      )
    )
    await waitFor(async () => {
      await user.click(trigger("Model"))
      const list = await screen.findByRole("listbox")
      expect(
        within(list)
          .getAllByRole("option")
          .map((o) => o.textContent)
      ).toEqual(["deepseek-flash", "deepseek-reasoner"])
      await user.keyboard("{Escape}")
    })

    await pick(user, "Model", "deepseek-reasoner")
    await waitFor(() => expect(trigger("Mode")).toHaveTextContent("Select"))
    expect(api.describeAgentOptions).toHaveBeenLastCalledWith(
      "open_code",
      null,
      { model: "deepseek-reasoner", provider: "custom_deepseek" },
      null,
      false
    )
    await pick(user, "Mode", "Chat")
    await pick(user, "Thinking", "On")
    await user.click(saveButton())
    expect(api.setCommitMessageSettings).toHaveBeenCalledWith(
      null,
      expect.objectContaining({
        agent: expect.objectContaining({
          agent_options: {
            mode_id: null,
            config_values: {
              provider: "custom_deepseek",
              model: "deepseek-reasoner",
              mode: "chat",
              thinking: "on",
            },
          },
        }),
      })
    )
  })

  it("opens a folder that follows the global settings on them", async () => {
    saved(new Map([[null, ON_MODEL_B]]))
    renderDialog(FOLDER.id)
    await waitFor(() => expect(trigger("Effort")).toHaveTextContent("Max"))
    expect(
      screen.getByRole("button", { name: "All folders (global defaults)" })
    ).toBeInTheDocument()
    expect(screen.queryByRole("tab", { name: "Global defaults" })).toBeNull()
  })

  it("keeps a folder no longer open pickable after opening on the global settings", async () => {
    saved(new Map([[null, ON_MODEL_B]]))
    api.listOpenFolderDetails.mockResolvedValue([])
    api.getFolder.mockResolvedValue(FOLDER)
    const user = userEvent.setup()
    renderDialog(FOLDER.id)
    await user.click(
      await screen.findByRole("button", {
        name: "All folders (global defaults)",
      })
    )
    await user.click(await screen.findByText("app"))
    await user.click(await screen.findByRole("tab", { name: "Custom" }))
    await waitFor(() => expect(trigger("Effort")).toHaveTextContent("Max"))
    await user.click(saveButton())
    expect(api.setCommitMessageSettings).toHaveBeenCalledWith(FOLDER.id, {
      ...ON_MODEL_B,
    })
  })

  it("lets a folder follow the global settings or keep its own", async () => {
    saved(new Map([[null, ON_MODEL_B]]))
    const user = userEvent.setup()
    renderDialog(FOLDER.id)
    // It opens on the global settings; picked in the scope picker, the
    // folder stays.
    const scope = await screen.findByRole("button", {
      name: "All folders (global defaults)",
    })
    await user.click(scope)
    await user.click(await screen.findByText("app"))
    const follow = await screen.findByRole("tab", { name: "Global defaults" })
    await waitFor(() => expect(follow).toHaveAttribute("data-state", "active"))
    expect(screen.queryByRole("switch", { name: "Use a specific agent" })).toBe(
      null
    )
    await user.click(saveButton())
    expect(api.deleteCommitMessageSettings).toHaveBeenCalledWith(FOLDER.id)
    expect(api.setCommitMessageSettings).not.toHaveBeenCalled()

    // Its own settings start from the global ones. The save above locks the
    // tabs until it lands, and a click on a locked tab is dropped.
    const own = screen.getByRole("tab", { name: "Custom" })
    await waitFor(() => expect(own).toBeEnabled())
    await user.click(own)
    await waitFor(() => expect(trigger("Effort")).toHaveTextContent("Max"))
    expect(trigger("Model")).toHaveTextContent("Model B")
    expect(screen.getByLabelText("Instructions")).toHaveValue(
      "Write in Chinese."
    )
    await user.click(
      screen.getByRole("switch", { name: "Commit automatically" })
    )
    await user.click(saveButton())
    expect(api.setCommitMessageSettings).toHaveBeenCalledWith(FOLDER.id, {
      ...ON_MODEL_B,
      auto_commit: false,
    })
  })

  it("opens a folder's own settings with its agent and picks", async () => {
    saved(new Map([[FOLDER.id, ON_MODEL_B]]))
    const user = userEvent.setup()
    renderDialog(FOLDER.id)
    const own = await screen.findByRole("tab", { name: "Custom" })
    await waitFor(() => expect(own).toHaveAttribute("data-state", "active"))
    await waitFor(() => expect(trigger("Effort")).toHaveTextContent("Max"))
    expect(
      screen.getByRole("switch", { name: "Use a specific agent" })
    ).toBeChecked()
    expect(api.describeAgentOptions).toHaveBeenCalledWith(
      "open_code",
      null,
      { model: "model-b" },
      null,
      false
    )

    await user.click(saveButton())
    expect(api.setCommitMessageSettings).toHaveBeenCalledWith(
      FOLDER.id,
      ON_MODEL_B
    )
    // One source: nothing to choose.
    expect(screen.queryByRole("combobox", { name: "Connection" })).toBeNull()
  })

  it("saves the source picked with the agent, its options as saved", async () => {
    vi.mocked(listSources).mockResolvedValue(TWO)
    saved(new Map([[FOLDER.id, ON_MODEL_B]]))
    const user = userEvent.setup()
    renderDialog(FOLDER.id)
    await waitFor(() => expect(trigger("Effort")).toHaveTextContent("Max"))
    await waitFor(() =>
      expect(trigger("Connection")).toHaveTextContent("Automatic")
    )
    await pick(user, "Connection", "Work")
    // Its options are read for that source first.
    await waitFor(() => expect(trigger("Effort")).toHaveTextContent("Max"))
    await user.click(saveButton())
    expect(api.setCommitMessageSettings).toHaveBeenCalledWith(
      FOLDER.id,
      onSource("open_code@work")
    )
  })

  it("keeps the source in a save that didn't touch it", async () => {
    vi.mocked(listSources).mockResolvedValue(TWO)
    saved(new Map([[FOLDER.id, onSource("open_code@work")]]))
    const user = userEvent.setup()
    renderDialog(FOLDER.id)
    await waitFor(() => expect(trigger("Effort")).toHaveTextContent("Max"))
    await waitFor(() => expect(trigger("Connection")).toHaveTextContent("Work"))
    await pick(user, "Effort", "Medium")
    await user.click(saveButton())
    const [, sent] = api.setCommitMessageSettings.mock.calls[0]
    expect(sent.agent.agent_options.config_values.effort).toBe("medium")
    expect(sent.agent.agent_instance).toBe("open_code@work")
  })

  it("keeps the global settings' source when a folder starts from them", async () => {
    vi.mocked(listSources).mockResolvedValue(TWO)
    saved(new Map([[null, onSource("open_code@work")]]))
    const user = userEvent.setup()
    renderDialog(FOLDER.id)
    await user.click(
      await screen.findByRole("button", {
        name: "All folders (global defaults)",
      })
    )
    await user.click(await screen.findByText("app"))
    await user.click(await screen.findByRole("tab", { name: "Custom" }))
    await waitFor(() => expect(trigger("Effort")).toHaveTextContent("Max"))
    await user.click(saveButton())
    expect(api.setCommitMessageSettings).toHaveBeenCalledWith(
      FOLDER.id,
      onSource("open_code@work")
    )
  })

  it("leaves another agent picked to its rules", async () => {
    saved(new Map([[FOLDER.id, onSource("open_code@work")]]))
    const user = userEvent.setup()
    renderDialog(FOLDER.id)
    await waitFor(() => expect(trigger("Effort")).toHaveTextContent("Max"))
    await pick(user, "Agent", "Codex")
    await waitFor(() => expect(trigger("Model")).toHaveTextContent("Select"))
    await pick(user, "Model", "Model B")
    await waitFor(() => expect(trigger("Effort")).toHaveTextContent("Select"))
    await pick(user, "Effort", "Max")
    await user.click(saveButton())
    expect(api.setCommitMessageSettings.mock.calls[0][1].agent).toMatchObject({
      agent_type: "codex",
      agent_instance: null,
    })
  })

  it("still shows a source removed since, with the rules to go back to", async () => {
    saved(new Map([[FOLDER.id, onSource("open_code@gone")]]))
    const user = userEvent.setup()
    renderDialog(FOLDER.id)
    await waitFor(() => expect(trigger("Effort")).toHaveTextContent("Max"))
    await waitFor(() => expect(trigger("Connection")).toHaveTextContent("gone"))
    await pick(user, "Connection", "Automatic")
    // Its options are read for that source first.
    await waitFor(() => expect(trigger("Effort")).toHaveTextContent("Max"))
    await user.click(saveButton())
    expect(api.setCommitMessageSettings).toHaveBeenCalledWith(
      FOLDER.id,
      onSource(null)
    )
  })
})

describe("PrTextSettingsDialog", () => {
  beforeEach(() => {
    __resetAgentOptionsCacheForTests()
    for (const fn of Object.values(api)) fn.mockReset()
    api.listOpenFolderDetails.mockResolvedValue([FOLDER])
    api.getFolder.mockResolvedValue(FOLDER)
    api.getPrTextSettings.mockResolvedValue({
      agent: null,
      instructions: "",
      include_issue_comments: true,
      auto_generate: false,
    })
    api.setPrTextSettings.mockImplementation(
      (_folderId: number | null, settings: unknown) => Promise.resolve(settings)
    )
    agents.list = [agent("open_code")]
  })

  it("saves its own switches and never touches the commit message settings", async () => {
    const user = userEvent.setup()
    const onOpenChange = vi.fn()
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <PrTextSettingsDialog
          open
          onOpenChange={onOpenChange}
          folderId={null}
        />
      </NextIntlClientProvider>
    )
    const comments = await screen.findByRole("switch", {
      name: "Read the issues' comments",
    })
    await waitFor(() => expect(comments).toBeChecked())
    expect(
      screen.queryByRole("switch", { name: "Commit automatically" })
    ).toBeNull()

    await user.click(comments)
    await user.click(
      screen.getByRole("switch", { name: "Generate when the dialog opens" })
    )
    await user.type(screen.getByLabelText("Instructions"), "Write in Chinese.")
    await user.click(saveButton())

    expect(api.setPrTextSettings).toHaveBeenCalledWith(null, {
      agent: null,
      instructions: "Write in Chinese.",
      include_issue_comments: false,
      auto_generate: true,
    })
    expect(api.getCommitMessageSettings).not.toHaveBeenCalled()
    expect(onOpenChange).toHaveBeenCalledWith(false)
  })

  it("saves the source its agent writes on", async () => {
    vi.mocked(listSources).mockResolvedValue(TWO)
    api.describeAgentOptions.mockImplementation(probe)
    const settings = {
      agent: ON_MODEL_B.agent,
      instructions: "",
      include_issue_comments: true,
      auto_generate: false,
    }
    api.getPrTextSettings.mockResolvedValue(settings)
    const user = userEvent.setup()
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <PrTextSettingsDialog open onOpenChange={vi.fn()} folderId={null} />
      </NextIntlClientProvider>
    )
    await waitFor(() => expect(trigger("Effort")).toHaveTextContent("Max"))
    await waitFor(() =>
      expect(trigger("Connection")).toHaveTextContent("Automatic")
    )
    await pick(user, "Connection", "Work")
    // Its options are read for that source first.
    await waitFor(() => expect(trigger("Effort")).toHaveTextContent("Max"))
    await user.click(saveButton())
    expect(api.setPrTextSettings).toHaveBeenCalledWith(null, {
      ...settings,
      agent: { ...ON_MODEL_B.agent, agent_instance: "open_code@work" },
    })
  })
})
