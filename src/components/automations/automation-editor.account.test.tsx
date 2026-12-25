import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import {
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  vi,
  type Mock,
} from "vitest"

import {
  refreshAgentInstances,
  resetAgentInstancesForTest,
} from "@/components/agents/instance-picker/use-agent-instances"
import enMessages from "@/i18n/messages/en.json"
import type { InstanceSummary } from "@/lib/agent-contract"
import { listAgentInstances } from "@/lib/api/agent-instances"
import type { Automation, AutomationDraft, FolderDetail } from "@/lib/types"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"

import { AutomationEditor } from "./automation-editor"

vi.mock("@/lib/api/agent-instances", () => ({
  listAgentInstances: vi.fn(),
}))
vi.mock("@/lib/platform", async (orig) => ({
  ...(await orig<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))
vi.mock("@/lib/api", async (orig) => ({
  ...(await orig<typeof import("@/lib/api")>()),
  automationComputeNextRun: vi.fn(async () => null),
}))
// The agent list: a pick of Codex, and the swap for one that can run when
// the agent shown can't.
vi.mock("@/components/chat/agent-selector", () => ({
  AgentSelector: ({
    onSelect,
    onFallback,
  }: {
    onSelect: (agent: string) => void
    onFallback?: (agent: string) => void
  }) => (
    <>
      <button type="button" onClick={() => onSelect("codex")}>
        pick codex
      </button>
      <button type="button" onClick={() => onFallback?.("claude_code")}>
        fall back to claude
      </button>
    </>
  ),
}))
// The composer, its menus and the options bar are the editor's own,
// tested there: a prompt typed, and no options.
vi.mock("@/components/chat/composer/rich-composer", async () => {
  const { forwardRef, useImperativeHandle } = await import("react")
  return {
    RichComposer: forwardRef(function RichComposer(_props, ref) {
      useImperativeHandle(ref, () => ({
        getText: () => "Run the checks",
        getEditor: () => null,
      }))
      return null
    }),
  }
})
vi.mock("@/lib/voice/use-composer-voice", async () => {
  const { fakeVoice } =
    await import("@/components/chat/composer/voice/fake-voice")
  const voice = fakeVoice({ visible: false })
  return { useComposerVoice: () => voice }
})
vi.mock("@/components/chat/composer/use-reference-search", () => ({
  useReferenceSearch: () => ({}),
}))
vi.mock("@/components/chat/composer/use-composer-mention-labels", () => ({
  useComposerMentionLabels: () => ({
    groupLabels: {},
    uiLabels: {},
    primaryAssistantName: "",
  }),
}))
vi.mock("@/components/chat/composer/use-composer-chrome-focus", () => ({
  useComposerChromeFocus: () => ({}),
}))
vi.mock("./composer-invocations", () => ({
  ComposerInvocationsPopup: () => null,
  useComposerInvocations: () => ({
    knownInvocations: [],
    detect: () => {},
    isOpen: false,
    onKeyDown: () => false,
  }),
}))
vi.mock("./agent-config-section", () => ({
  AgentConfigSection: () => null,
  effectiveSelections: (
    _snapshot: unknown,
    mode_id: string | null,
    config_values: Record<string, string>
  ) => ({ mode_id, config_values }),
  snapshotLabels: () => ({}),
  useBooleanOptionLabels: () => ({ on: "On", off: "Off" }),
}))
vi.mock("./use-agent-options", () => ({
  useAgentOptions: (agentType: string) => ({
    snapshot: null,
    snapshotAgentType: agentType,
    loading: false,
    current: true,
    error: null,
    reload: () => {},
    ensure: async () => null,
  }),
}))
vi.mock("./cron-builder-dialog", () => ({ CronBuilderDialog: () => null }))
vi.mock("@/components/shared/branch-picker", () => ({
  BranchPicker: () => null,
}))
vi.mock("@/components/shared/folder-select", () => ({
  FolderSelect: () => null,
}))

const CLAUDE: InstanceSummary = {
  id: "claude_code",
  name: "Claude Code",
  enabled: true,
}
const CLAUDE_WORK: InstanceSummary = {
  id: "claude_code@work",
  name: "Work",
  enabled: true,
  account_mode: "separate_folder",
}
const CODEX: InstanceSummary = { id: "codex", name: "Codex", enabled: true }
const CODEX_WORK: InstanceSummary = {
  id: "codex@work",
  name: "Codex work",
  enabled: true,
  account_mode: "separate_folder",
}

const REPO = {
  id: 1,
  name: "repo",
  path: "/repo",
  parent_id: null,
  kind: "regular",
} as unknown as FolderDetail

const listed = vi.mocked(listAgentInstances)

type Submit = Mock<(draft: AutomationDraft) => Promise<void>>

async function mount(automation: Automation | null = null) {
  const onSubmit: Submit = vi.fn<(draft: AutomationDraft) => Promise<void>>(
    async () => {}
  )
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <AutomationEditor
        automation={automation}
        onSubmit={onSubmit}
        onCancel={() => {}}
      />
    </NextIntlClientProvider>
  )
  fireEvent.change(screen.getByLabelText("Name"), {
    target: { value: "Nightly checks" },
  })
  await act(() => refreshAgentInstances())
  return onSubmit
}

const account = () => screen.queryByRole("combobox", { name: "Account" })

async function pickAccount(name: string) {
  const user = userEvent.setup()
  await user.click(account()!)
  await user.click(await screen.findByRole("option", { name }))
}

async function saved(onSubmit: Submit) {
  fireEvent.click(screen.getByRole("button", { name: "Save" }))
  await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1))
  return onSubmit.mock.calls[0][0] as AutomationDraft
}

beforeEach(() => {
  resetAgentInstancesForTest()
  resetAppWorkspaceStore()
  useAppWorkspaceStore.setState({ folders: [REPO], allFolders: [REPO] })
  listed.mockResolvedValue([CLAUDE, CLAUDE_WORK, CODEX, CODEX_WORK])
})

afterEach(() => {
  vi.clearAllMocks()
  resetAgentInstancesForTest()
})

describe("the automation editor's account", () => {
  it("saves the account picked for a session it launches", async () => {
    const onSubmit = await mount()
    await pickAccount("Work")
    const draft = await saved(onSubmit)
    expect(draft).toMatchObject({
      agent_type: "claude_code",
      agent_instance: "claude_code@work",
    })
  })

  it("saves the account picked for a task it enqueues", async () => {
    const onSubmit = await mount()
    fireEvent.click(screen.getByRole("button", { name: "Enqueue task" }))
    await pickAccount("Work")
    const draft = await saved(onSubmit)
    expect(draft.config.action).toBe("enqueue_task")
    expect(draft).toMatchObject({
      agent_type: "claude_code",
      agent_instance: "claude_code@work",
    })
  })

  it("never sends another agent's account once the agent shown is swapped for one that can run", async () => {
    const onSubmit = await mount()
    fireEvent.click(screen.getByRole("button", { name: "pick codex" }))
    await pickAccount("Codex work")
    // Codex turned off meanwhile: Claude Code is shown instead.
    fireEvent.click(screen.getByRole("button", { name: "fall back to claude" }))
    expect(account()).toHaveTextContent("Claude Code")
    const draft = await saved(onSubmit)
    expect(draft.agent_type).toBe("claude_code")
    expect(draft.agent_instance).toBe("claude_code")
  })

  it("keeps the account picked when it is deleted before the save, shown as removed until another is picked", async () => {
    const onSubmit = await mount()
    await pickAccount("Work")
    listed.mockResolvedValue([CLAUDE, CODEX])
    await act(() => refreshAgentInstances())
    expect(account()).toHaveTextContent("Removed account")
    const draft = await saved(onSubmit)
    expect(draft.agent_instance).toBe("claude_code@work")
  })

  it("leaves a stored account out of a save that didn't touch it, even one deleted", async () => {
    listed.mockResolvedValue([CLAUDE, CODEX])
    const onSubmit = await mount({
      id: 7,
      name: "Nightly checks",
      enabled: true,
      trigger_kind: "manual",
      cron: null,
      timezone: "UTC",
      agent_type: "claude_code",
      agent_instance: "claude_code@gone",
      root_folder_id: 1,
      isolation: "worktree_per_run",
      branch: null,
      is_remote_branch: false,
      config: {
        action: "launch_session",
        prompt_blocks: [{ type: "text", text: "Run the checks" }],
        display_text: "Run the checks",
        config_values: {},
      },
    } as unknown as Automation)
    expect(account()).toHaveTextContent("Removed account")
    const draft = await saved(onSubmit)
    expect(draft.agent_type).toBe("claude_code")
    expect(draft).not.toHaveProperty("agent_instance")
  })
})
