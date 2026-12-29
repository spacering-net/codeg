import { useEffect, type ReactNode } from "react"
import {
  act,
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
  KindSources,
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
import {
  claude,
  source,
} from "@/components/settings/agents/sources/test-fixtures"
import type { ImportProgress } from "@/components/import-sessions/import-sessions-window"

type StepSetter = (step: OnboardingState["step"]) => Promise<OnboardingState>
type Refresh = (instance?: AgentInstanceId) => Promise<ReadinessSnapshot[]>
type ApplyFix = (
  instance: AgentInstanceId,
  fix: ReadinessFix
) => Promise<ReadinessSnapshot>
type Subscribe = (cb: (snapshot: ReadinessSnapshot) => void) => () => void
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
  subscribeAgentReadiness: vi.fn<Subscribe>(() => () => {}),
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
const link = vi.hoisted(() => ({ isBack: () => {} }))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  onTransportReconnect: (callback: () => void) => {
    link.isBack = callback
    return () => {}
  },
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
const sources = vi.hoisted(() => ({ kinds: null as KindSources[] | null }))
vi.mock("@/stores/sources-store", () => ({
  useSources: (kind?: string) => ({
    kinds: sources.kinds,
    current: sources.kinds?.find((one) => one.kind === kind) ?? null,
  }),
}))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({ agents: [], fresh: true }),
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
// show what it was asked to preselect and tell how it stands.
const importer = vi.hoisted(() => ({
  tell: vi.fn() as (progress: ImportProgress) => void,
}))
vi.mock("@/components/import-sessions/import-sessions-window", () => ({
  ImportSessionsWindow: ({
    onProgress,
    preselectRecentDays,
  }: {
    onProgress: (progress: ImportProgress) => void
    preselectRecentDays?: number
  }) => {
    useEffect(() => {
      importer.tell = onProgress
    }, [onProgress])
    return (
      <div data-testid="import-sessions" data-recent-days={preselectRecentDays}>
        Import
      </div>
    )
  },
}))
vi.mock("@/components/ui/scroll-area", () => ({
  ScrollArea: ({ children }: { children: ReactNode }) => <div>{children}</div>,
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

/** The step shown, by its heading. */
function step(name: string) {
  return screen.findByRole("heading", { level: 1, name })
}

function button(name: string) {
  return screen.getByRole("button", { name })
}

/** The step indicator's own: a step that is behind says so. */
function indicator(name: string) {
  const steps = screen.getByRole("navigation", { name: "Setup steps" })
  return within(steps).getByRole("button", { name })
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
  sources.kinds = null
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

describe("OnboardingPage steps", () => {
  it("shows one step at a time, and where it is", async () => {
    renderPage()
    await step("Welcome to Codeg")
    expect(screen.getAllByRole("heading")).toHaveLength(1)
    expect(
      screen.getByRole("main", { name: "Welcome to Codeg" })
    ).toBeInTheDocument()
    expect(screen.getByRole("contentinfo")).toBeInTheDocument()

    expect(indicator("Welcome")).toHaveAttribute("aria-current", "step")
    for (const later of ["Agents", "History", "Project"]) {
      expect(indicator(later)).not.toHaveAttribute("aria-current")
      expect(indicator(later)).toBeDisabled()
    }
    expect(screen.queryByRole("button", { name: "Back" })).toBeNull()
  })

  it("goes on and back, the heading taking the focus", async () => {
    renderPage()
    const welcome = await step("Welcome to Codeg")
    // Opening the page moves nothing.
    expect(welcome).not.toHaveFocus()

    await userEvent.click(button("Get started"))
    expect(await step("Set up your agents")).toHaveFocus()
    expect(api.setOnboardingStep).toHaveBeenCalledWith("agents")
    expect(indicator("Agents")).toHaveAttribute("aria-current", "step")

    await userEvent.click(button("Back"))
    expect(await step("Welcome to Codeg")).toHaveFocus()
    // Reached before: gone to again without going through what is between.
    await userEvent.click(indicator("Agents"))
    expect(await step("Set up your agents")).toHaveFocus()
    expect(indicator("Welcome (done)")).toBeEnabled()
    expect(indicator("History")).toBeDisabled()
    expect(api.setOnboardingStep).toHaveBeenCalledTimes(1)
  })

  it("resumes where the user left, the earlier steps open", async () => {
    api.getOnboardingState.mockResolvedValue({ step: "history" })
    renderPage()
    await step("Bring in your history (optional)")
    await userEvent.click(indicator("Agents (done)"))
    expect(
      await screen.findByRole("list", { name: "Agents" })
    ).toBeInTheDocument()
    expect(indicator("History")).toBeEnabled()
    expect(indicator("Project")).toBeDisabled()
  })

  it("starts from the top when the saved progress can't be read", async () => {
    api.getOnboardingState.mockRejectedValue(new Error("offline"))
    renderPage()
    await step("Welcome to Codeg")
    expect(button("Get started")).toBeEnabled()
    expect(screen.getByRole("alert")).toHaveTextContent(
      "Couldn't read your setup progress: offline"
    )
  })
})

describe("Welcome step", () => {
  it("changes the language", async () => {
    api.updateSystemLanguageSettings.mockImplementation(async (s) => s)
    renderPage()
    await userEvent.click(
      await screen.findByRole("combobox", { name: "Language" })
    )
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

describe("Agents step", () => {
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
    const list = await screen.findByRole("list", { name: "Agents" })
    const names = within(list)
      .getAllByRole("listitem")
      .map((row) => row.textContent ?? "")
    expect(names).toHaveLength(6)
    expect(names[0]).toContain("Claude Code")
    expect(names[1]).toContain("Codex")
    expect(names[2]).toContain("Pi")
    expect(names[3]).toContain("OpenCode")
    expect(names[4]).toContain("Gemini CLI")
    expect(names[5]).toContain("Grok")

    expect(document.getElementById("readiness-row-kiro")).toBeNull()
    await userEvent.click(button("More agents (1)"))
    const more = await screen.findByRole("list", { name: "More agents" })
    expect(within(more).getByRole("listitem")).toHaveTextContent("Kiro CLI")
    await userEvent.click(button("Add an agent…"))
    expect(api.openSettingsWindow).toHaveBeenCalledWith("agents")
  })

  it("has nothing to unfold when every agent is listed", async () => {
    renderPage()
    await screen.findByRole("list", { name: "Agents" })
    expect(screen.queryByRole("button", { name: /More agents/ })).toBeNull()
    expect(button("Add an agent…")).toBeInTheDocument()
  })

  it("headlines the ready count, and goes on once an agent is ready", async () => {
    api.listAgentReadiness.mockResolvedValue([
      ready("claude_code"),
      ready("codex"),
      notInstalled("pi"),
    ])
    renderPage()
    await step("2 agents ready")
    await userEvent.click(button("Continue"))
    await step("Bring in your history (optional)")
    expect(api.setOnboardingStep).toHaveBeenCalledWith("history")
  })

  it("holds Continue until an agent is ready, and says so", async () => {
    renderPage()
    expect(
      await screen.findByText(
        "Each agent shows what it still needs. You can continue once one of them is ready."
      )
    ).toBeInTheDocument()
    expect(button("Continue")).toBeDisabled()
  })

  it("shows unknown sign-in as unknown, never as signed out", async () => {
    api.listAgentReadiness.mockResolvedValue(FEATURED_NONE_READY)
    renderPage()
    const list = await screen.findByRole("list", { name: "Agents" })
    const pi = within(list).getAllByRole("listitem")[2]
    expect(pi).toHaveTextContent("Sign-in status unknown")
    expect(pi).not.toHaveTextContent("Not signed in")
  })

  it("Set up all sets up the agents Codeg runs itself, and no other", async () => {
    api.listAgentReadiness.mockResolvedValue(FEATURED_NONE_READY)
    api.refreshAgentReadiness.mockImplementation(async (instance) =>
      instance ? [ready(instance)] : []
    )
    api.applyReadinessFix.mockImplementation(async (instance) =>
      ready(instance)
    )
    renderPage()
    await screen.findByRole("list", { name: "Agents" })

    await userEvent.click(button("Set up all"))

    // Codex installs while Claude Code's sign-in dialog is open.
    const dialog = await screen.findByRole("dialog", {
      name: "Sign in to claude_code",
    })
    expect(api.applyReadinessFix.mock.calls).toEqual([
      ["codex", "install"],
      ["open_code", "enable"],
    ])
    expect(button("Stop")).toBeInTheDocument()

    await userEvent.click(
      within(dialog).getByRole("button", { name: "Close sign-in" })
    )

    await step("4 agents ready")
    expect(api.refreshAgentReadiness).toHaveBeenCalledWith("claude_code")
    expect(api.applyReadinessFix).toHaveBeenCalledTimes(2)
    // Nothing left for it to do.
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "Stop" })).toBeNull()
    )
    expect(screen.queryByRole("button", { name: "Set up all" })).toBeNull()
  })

  // A phone that was locked: nothing tells it afterwards.
  it("Set up all is over when the install ended while the connection was gone", async () => {
    let emit: (snapshot: ReadinessSnapshot) => void = () => {}
    api.subscribeAgentReadiness.mockImplementationOnce((listener) => {
      emit = listener
      return () => {}
    })
    const installing: ReadinessSnapshot = {
      ...notInstalled("codex"),
      install: { type: "installing" },
    }
    api.listAgentReadiness.mockResolvedValue([notInstalled("codex")])
    api.applyReadinessFix.mockResolvedValue(installing)
    renderPage()
    await screen.findByRole("list", { name: "Agents" })
    await userEvent.click(button("Set up all"))
    await waitFor(() => expect(api.applyReadinessFix).toHaveBeenCalled())
    act(() => emit(installing))
    expect(button("Re-detect")).toBeDisabled()

    api.listAgentReadiness.mockResolvedValue([ready("codex")])
    act(() => link.isBack())
    await step("1 agent ready")
    await waitFor(() => expect(button("Re-detect")).toBeEnabled())
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull()
  })

  // Signing in would add another connection instead of mending that one.
  it("Set up all leaves an agent whose key isn't accepted to its row", async () => {
    sources.kinds = [
      claude(
        [
          source("claude_code@glm", {
            source_type: "provider",
            key_hint: "1f",
          }),
        ],
        { next: { type: "no_source", why: { type: "sign_in_needed" } } }
      ),
    ]
    api.listAgentReadiness.mockResolvedValue([needsSignIn("claude_code")])
    renderPage()
    await screen.findByRole("list", { name: "Agents" })
    expect(button("Change the key")).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Set up all" })).toBeNull()
  })

  it("can look again after the agents couldn't be read", async () => {
    api.listAgentReadiness.mockRejectedValue(new Error("busy"))
    api.refreshAgentReadiness.mockResolvedValue([ready("codex")])
    renderPage()
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Couldn't check your agents: busy"
    )
    await userEvent.click(button("Re-detect"))
    await step("1 agent ready")
    expect(screen.queryByRole("alert")).toBeNull()
  })

  it("opens a deep-linked row folded under More agents", async () => {
    api.getOnboardingState.mockResolvedValue({ step: "welcome" })
    api.listAgentReadiness.mockResolvedValue([
      ...FEATURED_NONE_READY,
      notInstalled("kiro"),
    ])
    renderPage({ initialSection: "agents", focusInstance: "kiro" })
    await screen.findByRole("list", { name: "More agents" })
    expect(document.getElementById("readiness-row-kiro")).toHaveAttribute(
      "data-highlighted",
      "true"
    )
  })
})

describe("History step", () => {
  const FOUND: ImportProgress = {
    phase: "ready",
    importable: 3,
    selected: 2,
    importSelected: () => {},
  }

  beforeEach(() => {
    api.getOnboardingState.mockResolvedValue({ step: "history" })
    api.listAgentReadiness.mockResolvedValue([
      ready("claude_code"),
      ready("codex"),
    ])
  })

  it("offers nothing to find until an agent is ready", async () => {
    api.listAgentReadiness.mockResolvedValue([notInstalled("codex")])
    renderPage()
    expect(
      await screen.findByText("Available once an agent is ready.")
    ).toBeInTheDocument()
    expect(
      screen.queryByRole("button", { name: "Find my projects" })
    ).toBeNull()
    expect(button("Skip")).toBeEnabled()
  })

  it("can be skipped", async () => {
    renderPage()
    expect(await screen.findByText("Claude Code and Codex")).toBeInTheDocument()
    await userEvent.click(button("Skip"))
    expect(api.setOnboardingStep).toHaveBeenCalledWith("done")
    await step("You're all set")
  })

  it("scans only on Find my projects, and imports from the one footer", async () => {
    renderPage()
    await screen.findByText("Claude Code and Codex")
    expect(screen.queryByTestId("import-sessions")).toBeNull()

    await userEvent.click(button("Find my projects"))
    // The last 30 days' projects start checked.
    expect(screen.getByTestId("import-sessions")).toHaveAttribute(
      "data-recent-days",
      "30"
    )
    expect(await step("Bring in your history (optional)")).toHaveFocus()
    // Nothing to choose from yet: it can only be left out.
    expect(screen.queryByRole("button", { name: "Import selected" })).toBeNull()

    const importSelected = vi.fn()
    act(() => importer.tell({ ...FOUND, selected: 0, importSelected }))
    expect(button("Import selected")).toBeDisabled()
    act(() => importer.tell({ ...FOUND, importSelected }))
    await userEvent.click(button("Import selected"))
    expect(importSelected).toHaveBeenCalledTimes(1)

    act(() => importer.tell({ ...FOUND, phase: "importing" }))
    expect(button("Importing…")).toBeDisabled()
    expect(button("Back")).toBeDisabled()
    expect(button("Skip")).toBeDisabled()
    expect(indicator("Welcome (done)")).toBeDisabled()

    act(() => importer.tell({ ...FOUND, phase: "done" }))
    expect(screen.queryByRole("button", { name: "Skip" })).toBeNull()
    await userEvent.click(button("Continue"))
    expect(api.setOnboardingStep).toHaveBeenCalledWith("done")
    await step("You're all set")
  })

  it("comes back out of the import, and on when nothing was found", async () => {
    renderPage()
    await screen.findByText("Claude Code and Codex")
    await userEvent.click(button("Find my projects"))
    await userEvent.click(button("Back"))
    expect(screen.queryByTestId("import-sessions")).toBeNull()
    expect(await step("Bring in your history (optional)")).toHaveFocus()

    await userEvent.click(button("Find my projects"))
    act(() => importer.tell({ ...FOUND, importable: 0, selected: 0 }))
    await userEvent.click(button("Skip"))
    await step("You're all set")
  })
})

describe("Done step", () => {
  const FOLDER_LABEL = "Project folder (optional)"
  const DEFAULT_AGENT = "New conversations start with Codex."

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
    await step("You're all set")
    expect(await screen.findByText(DEFAULT_AGENT)).toBeInTheDocument()
    // Starting is the way out here.
    expect(screen.queryByRole("button", { name: /Skip|without/ })).toBeNull()

    await userEvent.click(button("Start"))
    await waitFor(() => expect(onExit).toHaveBeenCalled())
    expect(api.finishOnboarding).toHaveBeenCalled()
    expect(api.openFolder).not.toHaveBeenCalled()
    expect(api.updateFolderDefaultAgent).not.toHaveBeenCalled()
    expect(loadLastActiveContext()).toBeNull()
  })

  it("starts a new conversation in the chosen folder with the default agent", async () => {
    api.openFolder.mockResolvedValue(folderDetail({ id: 7, path: "/work/app" }))
    renderPage()
    await screen.findByText(DEFAULT_AGENT)

    await userEvent.type(screen.getByLabelText(FOLDER_LABEL), "/work/app")
    await userEvent.click(button("Start"))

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
    await screen.findByText(DEFAULT_AGENT)

    await userEvent.type(screen.getByLabelText(FOLDER_LABEL), "/work/app")
    await userEvent.click(button("Start"))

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
    const recent = await screen.findByRole("group", { name: "Recent folders" })
    await userEvent.click(within(recent).getByRole("button", { name: "site" }))
    expect(screen.getByLabelText(FOLDER_LABEL)).toHaveValue("/work/site")

    await userEvent.click(button("Start"))
    await waitFor(() => expect(onExit).toHaveBeenCalled())
    expect(api.openFolder).toHaveBeenCalledWith("/work/site")
    expect(api.updateFolderDefaultAgent).not.toHaveBeenCalled()
    expect(loadLastActiveContext()).toEqual({ folderId: 3, isChat: false })
  })

  it("keeps the folder while the user looks at another step", async () => {
    renderPage()
    await userEvent.type(await screen.findByLabelText(FOLDER_LABEL), "/work/a")
    await userEvent.click(button("Back"))
    await step("Bring in your history (optional)")
    await userEvent.click(indicator("Project"))
    expect(await screen.findByLabelText(FOLDER_LABEL)).toHaveValue("/work/a")
  })

  it("stays and says why when the folder can't be opened", async () => {
    api.openFolder.mockRejectedValue(new Error("no such directory"))
    renderPage()

    await userEvent.type(await screen.findByLabelText(FOLDER_LABEL), "/nope")
    await userEvent.click(button("Start"))

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Couldn't open /nope: no such directory"
    )
    expect(api.finishOnboarding).not.toHaveBeenCalled()
    expect(onExit).not.toHaveBeenCalled()
    expect(loadLastActiveContext()).toBeNull()
    expect(button("Start")).toBeEnabled()
  })

  it("says so when no agent is ready", async () => {
    api.listAgentReadiness.mockResolvedValue([notInstalled("codex")])
    renderPage()
    expect(
      await screen.findByText(
        "No agent is ready yet. You can set one up any time in Settings → Agents."
      )
    ).toBeInTheDocument()
  })
})

describe("Leaving", () => {
  it("can skip the rest with a ready agent", async () => {
    api.getOnboardingState.mockResolvedValue({ step: "agents" })
    api.listAgentReadiness.mockResolvedValue([
      ready("claude_code"),
      notInstalled("codex"),
      notInstalled("pi"),
    ])
    renderPage()
    await step("1 agent ready")
    expect(
      screen.queryByRole("button", { name: "Start without an agent" })
    ).toBeNull()
    await userEvent.click(button("Skip setup"))
    await waitFor(() => expect(onExit).toHaveBeenCalled())
    expect(api.finishOnboarding).toHaveBeenCalled()
  })

  it("can start without an agent, and finishes onboarding", async () => {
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
})

describe("Opened again once onboarding is done", () => {
  beforeEach(() => {
    api.getOnboardingState.mockResolvedValue({ done: true, step: "done" })
    api.listAgentReadiness.mockResolvedValue([notInstalled("codex")])
  })

  it("at the agents: Done ends the visit, the other steps stay in reach", async () => {
    renderPage({ initialSection: "agents" })
    await step("Set up your agents")
    expect(screen.queryByRole("button", { name: "Back" })).toBeNull()
    expect(screen.queryByRole("button", { name: /without|Skip/ })).toBeNull()

    await userEvent.click(indicator("History"))
    await step("Bring in your history (optional)")
    expect(api.setOnboardingStep).not.toHaveBeenCalled()

    // No agent has to be ready to be done here.
    await userEvent.click(button("Done"))
    await waitFor(() => expect(onExit).toHaveBeenCalled())
  })

  it("at the start: the whole tour again", async () => {
    renderPage({ initialSection: "welcome" })
    await step("Welcome to Codeg")
    await userEvent.click(button("Get started"))
    await step("Set up your agents")
    expect(button("Back")).toBeInTheDocument()
    expect(button("Continue")).toBeDisabled()
    expect(indicator("Project")).toBeEnabled()
  })
})
