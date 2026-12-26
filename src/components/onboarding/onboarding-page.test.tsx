import {
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type {
  AgentInstanceId,
  OnboardingState,
  ReadinessFix,
  ReadinessSnapshot,
} from "@/lib/agent-contract"
import { loadLastActiveContext } from "@/lib/last-active-context-storage"
import type {
  AgentType,
  FolderDetail,
  FolderHistoryEntry,
  SystemLanguageSettings,
} from "@/lib/types"
import {
  needsSignIn,
  notInstalled,
  ready,
} from "@/components/agents/readiness-row/test-fixtures"

type StepSetter = (step: OnboardingState["step"]) => Promise<OnboardingState>
type Refresh = (instance?: AgentInstanceId) => Promise<ReadinessSnapshot[]>
type ApplyFix = (
  instance: AgentInstanceId,
  fix: ReadinessFix
) => Promise<ReadinessSnapshot>
type SaveLanguage = (
  settings: SystemLanguageSettings
) => Promise<SystemLanguageSettings>
type SetFolderAgent = (
  folderId: number,
  agent: AgentType | null
) => Promise<FolderDetail>

const api = vi.hoisted(() => ({
  getOnboardingState: vi.fn<() => Promise<OnboardingState>>(),
  setOnboardingStep: vi.fn<StepSetter>(),
  finishOnboarding: vi.fn<() => Promise<OnboardingState>>(),
  shouldOfferAgentGuide: vi.fn(async () => false),
  listAgentReadiness: vi.fn<() => Promise<ReadinessSnapshot[]>>(),
  refreshAgentReadiness: vi.fn<Refresh>(),
  applyReadinessFix: vi.fn<ApplyFix>(),
  subscribeAgentReadiness: vi.fn(() => () => {}),
  openSettingsWindow: vi.fn(async () => {}),
  updateSystemLanguageSettings: vi.fn<SaveLanguage>(),
  openFolder: vi.fn<(path: string) => Promise<FolderDetail>>(),
  openFolderInWorkspace: vi.fn<(path: string) => Promise<FolderDetail>>(),
  isWelcomeWindow: vi.fn(() => false),
  updateFolderDefaultAgent: vi.fn<SetFolderAgent>(),
  loadFolderHistory: vi.fn<() => Promise<FolderHistoryEntry[]>>(),
  setLanguageSettings: vi.fn(),
  toastError: vi.fn(),
}))

vi.mock("@/lib/api/onboarding", () => ({
  getOnboardingState: api.getOnboardingState,
  setOnboardingStep: api.setOnboardingStep,
  finishOnboarding: api.finishOnboarding,
  shouldOfferAgentGuide: api.shouldOfferAgentGuide,
}))
vi.mock("@/lib/api/agent-readiness", () => ({
  listAgentReadiness: api.listAgentReadiness,
  refreshAgentReadiness: api.refreshAgentReadiness,
  applyReadinessFix: api.applyReadinessFix,
  subscribeAgentReadiness: api.subscribeAgentReadiness,
}))
vi.mock("@/lib/api", () => ({
  openSettingsWindow: api.openSettingsWindow,
  updateSystemLanguageSettings: api.updateSystemLanguageSettings,
  openFolder: api.openFolder,
  openFolderInWorkspace: api.openFolderInWorkspace,
  updateFolderDefaultAgent: api.updateFolderDefaultAgent,
  loadFolderHistory: api.loadFolderHistory,
}))
vi.mock("@/lib/browser/window-label", () => ({
  isWelcomeWindow: api.isWelcomeWindow,
}))
vi.mock("@/components/i18n-provider", () => ({
  useAppI18n: () => ({
    languageSettings: { mode: "system", language: "en" },
    languageSettingsLoaded: true,
    setLanguageSettings: api.setLanguageSettings,
  }),
}))
vi.mock("sonner", () => ({ toast: { error: api.toastError } }))
vi.mock("@/stores/sources-store", () => ({
  useSources: () => ({ kinds: null, current: null }),
}))
vi.mock("@/components/settings/agents/sources", () => ({
  AddSourceDialog: () => null,
}))
vi.mock("@/components/agents/sign-in", () => ({
  AgentSignInDialog: ({
    instance,
    open,
    onOpenChange,
  }: {
    instance: string
    open: boolean
    onOpenChange: (open: boolean) => void
  }) =>
    open ? (
      <div role="dialog" aria-label={`Sign in to ${instance}`}>
        <button type="button" onClick={() => onOpenChange(false)}>
          Close sign-in
        </button>
      </div>
    ) : null,
}))
// The import-sessions window is reused as is; here it only has to show up,
// show what it was asked to preselect and hand back its close.
vi.mock("@/components/import-sessions/import-sessions-window", () => ({
  ImportSessionsWindow: ({
    onClose,
    preselectRecentDays,
  }: {
    onClose: () => void
    preselectRecentDays?: number
  }) => (
    <div data-testid="import-sessions" data-recent-days={preselectRecentDays}>
      <button type="button" onClick={onClose}>
        Close import
      </button>
    </div>
  ),
}))

import { OnboardingPage, type OnboardingPageProps } from "./onboarding-page"

const onExit = vi.fn()

function renderPage(props: Partial<OnboardingPageProps> = {}) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
      <OnboardingPage onExit={onExit} {...props} />
    </NextIntlClientProvider>
  )
}

const FEATURED_NONE_READY = [
  needsSignIn("claude_code"),
  notInstalled("codex"),
  ready("pi", "unknown"),
  {
    ...notInstalled("open_code"),
    launch: { type: "blocked", reason: "disabled" },
    fix: "enable",
  } satisfies ReadinessSnapshot,
  notInstalled("gemini"),
]

function region(name: string) {
  return screen.findByRole("region", { name })
}

function folderDetail(
  folder: Pick<FolderDetail, "id" | "path"> & Partial<FolderDetail>
): FolderDetail {
  return {
    name: folder.path.split("/").pop() ?? folder.path,
    git_branch: null,
    default_agent_type: null,
    last_opened_at: "2026-12-21T09:00:00Z",
    sort_order: 0,
    color: "inherit",
    parent_id: null,
    kind: "regular",
    alias: null,
    group_id: null,
    ...folder,
  }
}

beforeEach(() => {
  vi.clearAllMocks()
  localStorage.clear()
  api.isWelcomeWindow.mockReturnValue(false)
  api.loadFolderHistory.mockResolvedValue([])
  api.updateFolderDefaultAgent.mockImplementation(async (id, agent) =>
    folderDetail({ id, path: "/work/app", default_agent_type: agent })
  )
  api.getOnboardingState.mockResolvedValue({ step: "welcome" })
  api.setOnboardingStep.mockImplementation(async (step) => ({ step }))
  api.finishOnboarding.mockResolvedValue({ done: true, step: "done" })
  api.listAgentReadiness.mockResolvedValue([
    needsSignIn("claude_code"),
    notInstalled("codex"),
    notInstalled("pi"),
    notInstalled("open_code"),
    notInstalled("gemini"),
  ])
  api.refreshAgentReadiness.mockResolvedValue([])
})
afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

describe("OnboardingPage layout", () => {
  it("has a main landmark, one region per section and a footer", async () => {
    renderPage()
    expect(
      await screen.findByRole("heading", { level: 1, name: "Welcome to Codeg" })
    ).toBeInTheDocument()
    // Once loaded: the loading view has a landmark of its own.
    expect(screen.getByRole("main")).toBeInTheDocument()
    for (const name of [
      "Welcome to Codeg",
      "Set up your agents",
      "Bring in your history (optional)",
      "You're all set",
    ]) {
      expect(await region(name)).toBeInTheDocument()
    }
    expect(screen.getAllByRole("heading", { level: 2 })).toHaveLength(3)
    expect(screen.getByRole("contentinfo")).toBeInTheDocument()
  })
})

describe("Welcome section", () => {
  it("locks the later sections until Get started", async () => {
    renderPage()
    const agents = await region("Set up your agents")
    expect(agents).toHaveTextContent("Finish the step above to continue.")
    expect(within(agents).queryByRole("listitem")).toBeNull()

    await userEvent.click(screen.getByRole("button", { name: /Get started/ }))

    expect(api.setOnboardingStep).toHaveBeenCalledWith("agents")
    expect(await within(agents).findAllByRole("listitem")).not.toHaveLength(0)
    expect(screen.queryByRole("button", { name: /Get started/ })).toBeNull()
  })

  it("changes the language", async () => {
    api.updateSystemLanguageSettings.mockImplementation(async (s) => s)
    renderPage()
    await userEvent.click(await screen.findByRole("combobox"))
    await userEvent.click(await screen.findByRole("option", { name: "日本語" }))
    await waitFor(() =>
      expect(api.updateSystemLanguageSettings).toHaveBeenCalledWith({
        mode: "manual",
        language: "ja",
      })
    )
    expect(api.setLanguageSettings).toHaveBeenCalledWith({
      mode: "manual",
      language: "ja",
    })
  })
})

describe("Agents section", () => {
  beforeEach(() => {
    api.getOnboardingState.mockResolvedValue({ step: "agents" })
  })

  it("lists featured agents in order, then detected ones, then the rest folded", async () => {
    api.listAgentReadiness.mockResolvedValue([
      notInstalled("kiro"),
      needsSignIn("grok"),
      ...FEATURED_NONE_READY,
    ])
    renderPage()
    const featured = await screen.findByRole("list", {
      name: "Featured agents",
    })
    const names = within(featured)
      .getAllByRole("listitem")
      .map((row) => row.textContent ?? "")
    expect(names[0]).toContain("Claude Code")
    expect(names[1]).toContain("Codex")
    expect(names[2]).toContain("Pi")
    expect(names[3]).toContain("OpenCode")
    expect(names[4]).toContain("Gemini CLI")

    const detected = screen.getByRole("list", { name: "Other agents found" })
    const others = within(detected).getAllByRole("listitem")
    expect(others).toHaveLength(1)
    expect(others[0]).toHaveTextContent("Grok")

    const more = screen.getByRole("button", { name: "More agents (1)" })
    expect(document.getElementById("readiness-row-kiro")).toBeNull()
    await userEvent.click(more)
    const moreList = await screen.findByRole("list", { name: "More agents" })
    expect(within(moreList).getByRole("listitem")).toHaveTextContent("Kiro CLI")
  })

  it("headlines the ready count once an agent is ready", async () => {
    api.listAgentReadiness.mockResolvedValue([
      ready("claude_code"),
      ready("codex"),
      notInstalled("pi"),
    ])
    renderPage()
    expect(await region("2 agents ready")).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Continue" })).toBeEnabled()
  })

  it("holds Continue until an agent is ready", async () => {
    renderPage()
    await region("Set up your agents")
    expect(
      await screen.findByText("Continue once an agent is ready.")
    ).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled()
  })

  it("shows unknown sign-in as unknown, never as signed out", async () => {
    api.listAgentReadiness.mockResolvedValue(FEATURED_NONE_READY)
    renderPage()
    const featured = await screen.findByRole("list", {
      name: "Featured agents",
    })
    const pi = within(featured).getAllByRole("listitem")[2]
    expect(pi).toHaveTextContent("Sign-in status unknown")
    expect(pi).not.toHaveTextContent("Not signed in")
  })

  it("Set up all sets up Claude Code, Codex and Pi, and no other", async () => {
    api.listAgentReadiness.mockResolvedValue(FEATURED_NONE_READY)
    api.refreshAgentReadiness.mockImplementation(async (instance) =>
      instance ? [ready(instance)] : []
    )
    api.applyReadinessFix.mockImplementation(async (instance) =>
      ready(instance)
    )
    renderPage()
    await screen.findByRole("list", { name: "Featured agents" })

    await userEvent.click(screen.getByRole("button", { name: "Set up all" }))

    // Codex installs while Claude Code's sign-in dialog is open.
    const dialog = await screen.findByRole("dialog", {
      name: "Sign in to claude_code",
    })
    expect(api.applyReadinessFix.mock.calls).toEqual([["codex", "install"]])
    expect(screen.getByRole("button", { name: "Stop" })).toBeInTheDocument()

    await userEvent.click(
      within(dialog).getByRole("button", { name: "Close sign-in" })
    )

    expect(await region("3 agents ready")).toBeInTheDocument()
    expect(api.refreshAgentReadiness).toHaveBeenCalledWith("claude_code")
    expect(api.applyReadinessFix).toHaveBeenCalledTimes(1)
    // Nothing left for it to do.
    expect(
      await screen.findByRole("button", { name: "Set up all" })
    ).toBeDisabled()
  })

  it("opens a deep-linked row folded under More agents", async () => {
    api.getOnboardingState.mockResolvedValue({ step: "welcome" })
    api.listAgentReadiness.mockResolvedValue([
      ...FEATURED_NONE_READY,
      notInstalled("kiro"),
    ])
    renderPage({ initialSection: "agents", focusInstance: "kiro" })
    await screen.findByRole("list", { name: "More agents" })
    expect(document.getElementById("readiness-row-kiro")).toHaveClass("ring-2")
  })
})

describe("History section", () => {
  beforeEach(() => {
    api.getOnboardingState.mockResolvedValue({ step: "history" })
  })

  it("stays locked until an agent is ready", async () => {
    renderPage()
    const history = await region("Bring in your history (optional)")
    expect(
      await within(history).findByText("Available once an agent is ready.")
    ).toBeInTheDocument()
    expect(
      within(history).queryByRole("button", { name: /Find my projects/ })
    ).toBeNull()
  })

  it("scans only on Find my projects, with the existing import window", async () => {
    api.listAgentReadiness.mockResolvedValue([
      ready("claude_code"),
      ready("codex"),
    ])
    renderPage()
    const history = await region("Bring in your history (optional)")
    expect(
      await within(history).findByText(
        "Codeg can read the history of Claude Code and Codex and bring in the folders and conversations you've worked in."
      )
    ).toBeInTheDocument()
    expect(screen.queryByTestId("import-sessions")).toBeNull()

    await userEvent.click(
      within(history).getByRole("button", { name: /Find my projects/ })
    )
    // The last 30 days' projects start checked.
    expect(screen.getByTestId("import-sessions")).toHaveAttribute(
      "data-recent-days",
      "30"
    )

    await userEvent.click(screen.getByRole("button", { name: "Close import" }))
    expect(api.setOnboardingStep).toHaveBeenCalledWith("done")
    expect(screen.queryByTestId("import-sessions")).toBeNull()
  })

  it("can be skipped", async () => {
    api.listAgentReadiness.mockResolvedValue([ready("codex")])
    renderPage()
    const history = await region("Bring in your history (optional)")
    await userEvent.click(
      await within(history).findByRole("button", { name: "Skip" })
    )
    expect(api.setOnboardingStep).toHaveBeenCalledWith("done")
  })

  it("resumes with the earlier sections open", async () => {
    renderPage()
    await region("Bring in your history (optional)")
    expect(screen.queryByRole("button", { name: /Get started/ })).toBeNull()
    expect(
      await screen.findByRole("list", { name: "Featured agents" })
    ).toBeInTheDocument()
  })
})

describe("Done section", () => {
  const FOLDER_LABEL = "Project folder (optional)"

  beforeEach(() => {
    api.getOnboardingState.mockResolvedValue({ step: "done" })
    api.listAgentReadiness.mockResolvedValue([
      needsSignIn("claude_code"),
      ready("codex"),
      ready("pi"),
    ])
  })

  it("names the default agent and, with no folder, starts in the workspace", async () => {
    renderPage()
    const done = await region("You're all set")
    expect(
      await within(done).findByText("New conversations start with Codex.")
    ).toBeInTheDocument()

    await userEvent.click(within(done).getByRole("button", { name: /Start/ }))
    await waitFor(() => expect(onExit).toHaveBeenCalled())
    expect(api.finishOnboarding).toHaveBeenCalled()
    expect(api.openFolder).not.toHaveBeenCalled()
    expect(api.updateFolderDefaultAgent).not.toHaveBeenCalled()
    expect(loadLastActiveContext()).toBeNull()
  })

  it("starts a new conversation in the chosen folder with the default agent", async () => {
    api.openFolder.mockResolvedValue(folderDetail({ id: 7, path: "/work/app" }))
    renderPage()
    const done = await region("You're all set")
    await within(done).findByText("New conversations start with Codex.")

    await userEvent.type(within(done).getByLabelText(FOLDER_LABEL), "/work/app")
    await userEvent.click(within(done).getByRole("button", { name: /Start/ }))

    await waitFor(() => expect(onExit).toHaveBeenCalled())
    expect(api.openFolder).toHaveBeenCalledWith("/work/app")
    expect(api.updateFolderDefaultAgent).toHaveBeenCalledWith(7, "codex")
    // The workspace's first load opens a new conversation where this points.
    expect(loadLastActiveContext()).toEqual({ folderId: 7, isChat: false })
    expect(api.finishOnboarding).toHaveBeenCalled()
    expect(api.openFolder.mock.invocationCallOrder[0]).toBeLessThan(
      api.finishOnboarding.mock.invocationCallOrder[0]
    )
  })

  it("tells the workspace beside it to open the folder, in its own window", async () => {
    const folder = folderDetail({ id: 7, path: "/work/app" })
    api.isWelcomeWindow.mockReturnValue(true)
    api.openFolder.mockResolvedValue(folder)
    api.openFolderInWorkspace.mockResolvedValue(folder)
    renderPage()
    const done = await region("You're all set")
    await within(done).findByText("New conversations start with Codex.")

    await userEvent.type(within(done).getByLabelText(FOLDER_LABEL), "/work/app")
    await userEvent.click(within(done).getByRole("button", { name: /Start/ }))

    await waitFor(() => expect(onExit).toHaveBeenCalled())
    expect(api.openFolderInWorkspace).toHaveBeenCalledWith("/work/app")
    // After the agent is set, so the new conversation there starts with it.
    expect(
      api.updateFolderDefaultAgent.mock.invocationCallOrder[0]
    ).toBeLessThan(api.openFolderInWorkspace.mock.invocationCallOrder[0])
    expect(loadLastActiveContext()).toBeNull()
  })

  it("offers recent folders and keeps a folder's own default agent", async () => {
    api.loadFolderHistory.mockResolvedValue([
      {
        id: 3,
        path: "/work/site",
        name: "site",
        last_opened_at: "2026-12-20T09:00:00Z",
      },
    ])
    api.openFolder.mockResolvedValue(
      folderDetail({
        id: 3,
        path: "/work/site",
        default_agent_type: "claude_code",
      })
    )
    renderPage()
    const done = await region("You're all set")
    const recent = await within(done).findByRole("group", {
      name: "Recent folders",
    })
    await userEvent.click(within(recent).getByRole("button", { name: "site" }))
    expect(within(done).getByLabelText(FOLDER_LABEL)).toHaveValue("/work/site")

    await userEvent.click(within(done).getByRole("button", { name: /Start/ }))
    await waitFor(() => expect(onExit).toHaveBeenCalled())
    expect(api.openFolder).toHaveBeenCalledWith("/work/site")
    expect(api.updateFolderDefaultAgent).not.toHaveBeenCalled()
    expect(loadLastActiveContext()).toEqual({ folderId: 3, isChat: false })
  })

  it("stays and says why when the folder can't be opened", async () => {
    api.openFolder.mockRejectedValue(new Error("no such directory"))
    renderPage()
    const done = await region("You're all set")

    await userEvent.type(within(done).getByLabelText(FOLDER_LABEL), "/nope")
    await userEvent.click(within(done).getByRole("button", { name: /Start/ }))

    expect(await within(done).findByRole("alert")).toHaveTextContent(
      "Couldn't open /nope: no such directory"
    )
    expect(api.finishOnboarding).not.toHaveBeenCalled()
    expect(onExit).not.toHaveBeenCalled()
    expect(loadLastActiveContext()).toBeNull()
    expect(within(done).getByRole("button", { name: /Start/ })).toBeEnabled()
  })

  it("says so when no agent is ready", async () => {
    api.getOnboardingState.mockResolvedValue({ done: true, step: "done" })
    api.listAgentReadiness.mockResolvedValue([notInstalled("codex")])
    renderPage()
    const done = await region("You're all set")
    expect(
      await within(done).findByText(
        "No agent is ready yet. You can set one up any time in Settings → Agents."
      )
    ).toBeInTheDocument()
  })
})

describe("Leaving", () => {
  it("can start with a ready agent, whatever is left to set up", async () => {
    api.getOnboardingState.mockResolvedValue({ step: "agents" })
    api.listAgentReadiness.mockResolvedValue([
      ready("claude_code"),
      notInstalled("codex"),
      notInstalled("pi"),
    ])
    renderPage()
    await userEvent.click(await screen.findByRole("button", { name: "Start" }))
    await waitFor(() => expect(onExit).toHaveBeenCalled())
    expect(api.finishOnboarding).toHaveBeenCalled()
    expect(
      screen.queryByRole("button", { name: "Start without an agent" })
    ).toBeNull()
  })

  it("leaves starting to the last section once that is open", async () => {
    api.getOnboardingState.mockResolvedValue({ step: "done" })
    api.listAgentReadiness.mockResolvedValue([ready("codex")])
    renderPage()
    const done = await region("You're all set")
    await within(done).findByText("New conversations start with Codex.")
    expect(screen.getAllByRole("button", { name: "Start" })).toHaveLength(1)
  })

  it("Start without an agent is always there and finishes onboarding", async () => {
    renderPage()
    await userEvent.click(
      await screen.findByRole("button", { name: "Start without an agent" })
    )
    await waitFor(() => expect(onExit).toHaveBeenCalled())
    expect(api.finishOnboarding).toHaveBeenCalled()
  })

  it("leaves even when finishing fails", async () => {
    api.finishOnboarding.mockRejectedValue(new Error("db locked"))
    vi.spyOn(console, "error").mockImplementation(() => {})
    renderPage()
    await userEvent.click(
      await screen.findByRole("button", { name: "Start without an agent" })
    )
    await waitFor(() => expect(onExit).toHaveBeenCalled())
  })

  it("starts from the top when the saved progress can't be read", async () => {
    api.getOnboardingState.mockRejectedValue(new Error("offline"))
    renderPage()
    expect(
      await screen.findByRole("button", { name: /Get started/ })
    ).toBeInTheDocument()
    expect(screen.getByRole("alert")).toHaveTextContent(
      "Couldn't read your setup progress: offline"
    )
  })
})
