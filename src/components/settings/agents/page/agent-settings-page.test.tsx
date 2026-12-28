import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { toast } from "sonner"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  needsSignIn,
  notInstalled,
  readinessFor,
  ready,
} from "@/components/agents/readiness-row/test-fixtures"
import enMessages from "@/i18n/messages/en.json"
import type { ReadinessSnapshot } from "@/lib/agent-contract"
import {
  acpClearBinaryCache,
  acpDeleteCustomAgent,
  acpDetectAgentLocalVersion,
  acpDownloadAgentBinary,
  acpFetchAgentLatestRelease,
  acpGetAgentStatus,
  acpListAgents,
  acpPreflight,
  acpPrepareNpxAgent,
  acpReorderAgents,
  acpUninstallAgent,
  acpUpdateAgentEnv,
  acpUpdateSystemAgent,
} from "@/lib/api"
import {
  applyReadinessFix,
  listAgentReadiness,
  refreshAgentReadiness,
  subscribeAgentReadiness,
  upgradeAgents,
} from "@/lib/api/agent-readiness"
import { openWelcomePage } from "@/lib/api/onboarding"
import { listSources } from "@/lib/api/sources"
import type { AcpAgentInfo, AgentLatestRelease, AgentType } from "@/lib/types"
import { resetSourcesForTest } from "@/stores/sources-store"

import type { AgentSettingsParts } from "../agent-settings-parts"
import { claude, source } from "../sources/test-fixtures"
import {
  AcpAgentSettings,
  type AcpAgentSettingsProps,
} from "./agent-settings-page"
import { OWN_MODELS_ID } from "./defaults/own-models"
import { agentInfo } from "./test-fixtures"
import { discardTexts } from "./text-drafts"

vi.mock("@/lib/api", async (orig) =>
  // A call a test doesn't set up never settles, and none reaches a backend.
  Object.fromEntries(
    Object.entries(await orig<Record<string, unknown>>()).map(
      ([name, value]) => [
        name,
        typeof value === "function"
          ? vi.fn(() => new Promise(() => {}))
          : value,
      ]
    )
  )
)

vi.mock("next/navigation", () => ({
  useSearchParams: () => new URLSearchParams(window.location.search),
}))

vi.mock("@/lib/api/agent-readiness", () => ({
  applyReadinessFix: vi.fn(() => new Promise(() => {})),
  cancelAgentInstall: vi.fn(async () => {}),
  listAgentReadiness: vi.fn(async () => []),
  refreshAgentReadiness: vi.fn(async () => []),
  subscribeAgentReadiness: vi.fn(() => () => {}),
  upgradeAgents: vi.fn(async () => {}),
}))

vi.mock("@/lib/api/sources", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/sources")>()),
  listSources: vi.fn(async () => []),
}))

vi.mock("@/lib/api/onboarding", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/onboarding")>()),
  openWelcomePage: vi.fn(async () => {}),
}))

const connection = vi.hoisted(() => ({ back: new Set<() => void>() }))
vi.mock("@/lib/platform", async (orig) => ({
  ...(await orig<typeof import("@/lib/platform")>()),
  subscribe: vi.fn(async (event: string, handler: (value: unknown) => void) => {
    if (event === "app://agent-install") print = handler
    return () => {}
  }),
  onTransportReconnect: (callback: () => void) => {
    connection.back.add(callback)
    return () => connection.back.delete(callback)
  },
}))

vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn(), info: vi.fn(), warning: vi.fn() },
}))

vi.mock("motion/react", async (orig) => ({
  ...(await orig<typeof import("motion/react")>()),
  ...(await import("./test-motion")).motionStandIn,
}))

// The connections and the dialogs have tests of their own; here, only what
// they are opened with.
vi.mock("@/components/settings/agents/sources", async (orig) => ({
  ...(await orig<typeof import("@/components/settings/agents/sources")>()),
  AgentSources: ({
    kind,
    focusSource,
    onFocusSource,
    onOpenOwnModels,
  }: {
    kind: string
    focusSource?: string | null
    onFocusSource?: (id: string | null) => void
    onOpenOwnModels?: () => void
  }) => (
    <div data-testid="connections">
      {focusSource ?? `all of ${kind}`}
      <button type="button" onClick={() => onFocusSource?.(`${kind}@work`)}>
        Work
      </button>
      <button type="button" onClick={onOpenOwnModels}>
        Its models
      </button>
    </div>
  ),
  AddSourceDialog: ({ kind, open }: { kind: string; open: boolean }) =>
    open ? <div data-testid="connect">{kind}</div> : null,
}))

vi.mock("@/components/settings/agents/sources/change-key-dialog", () => ({
  ChangeKeyDialog: ({
    id,
    open,
    onSaved,
  }: {
    id: string
    open: boolean
    onSaved: () => void
  }) =>
    open ? (
      <button type="button" onClick={onSaved}>
        save the key of {id}
      </button>
    ) : null,
}))

vi.mock("@/components/agents/sign-in", async (orig) => ({
  ...(await orig<typeof import("@/components/agents/sign-in")>()),
  AgentSignInDialog: ({
    instance,
    name,
    open,
  }: {
    instance: string
    name?: string
    open: boolean
  }) =>
    open ? (
      <div data-testid="sign-in">
        {instance}, {name}
      </div>
    ) : null,
}))

vi.mock("@/components/settings/agents/install/agent-install-dialog", () => ({
  AgentInstallDialog: ({
    instance,
    open,
  }: {
    instance: string
    open: boolean
  }) => (open ? <div data-testid="install">{instance}</div> : null),
}))

const GEMINI = agentInfo({
  agent_type: "gemini",
  name: "Gemini CLI",
  system_instructions_file_path: "/home/test/.gemini/GEMINI.md",
  system_instructions_content: "# As stored",
})
const GROK = agentInfo({ agent_type: "grok", name: "Grok", sort_order: 1 })
const CLINE = agentInfo({ agent_type: "cline", name: "Cline", sort_order: 2 })
const CLAUDE = agentInfo({ agent_type: "claude_code", name: "Claude Code" })
const OPENCODE = agentInfo({
  agent_type: "open_code",
  name: "OpenCode",
  distribution_type: "native",
  registry_version: "2.0.0",
  installed_version: "2.0.0",
})
const ANTIGRAVITY = agentInfo({
  agent_type: "antigravity",
  name: "Google Antigravity",
  distribution_type: "binary",
  registry_version: "2.0.0",
  installed_version: "2.0.0",
})
const GOOSE = agentInfo({
  agent_type: "custom:goose",
  name: "Goose",
  sort_order: 3,
})

/** What the backend has of the agents. */
let stored: AcpAgentInfo[] = []
/** An install prints something. */
let print: (event: unknown) => void = () => {}
/** The backend says an agent's readiness changed. */
let push: (snapshot: ReadinessSnapshot) => void = () => {}

const page = (props: AcpAgentSettingsProps = {}) => (
  <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
    <AcpAgentSettings {...props} />
  </NextIntlClientProvider>
)

async function show(agents: AcpAgentInfo[], props: AcpAgentSettingsProps = {}) {
  stored = agents
  const view = render(page(props))
  await waitFor(() =>
    expect(document.querySelector("[data-agent-type]")).not.toBeNull()
  )
  return view
}

const rowOf = (agentType: AgentType) =>
  within(
    document.querySelector<HTMLElement>(`[data-agent-type="${agentType}"]`)!
  )
const nameOf = ({ agent_type: agentType, name }: AcpAgentInfo) =>
  rowOf(agentType).getByRole("button", { name })
const isOpen = (agent: AcpAgentInfo) =>
  nameOf(agent).getAttribute("aria-expanded") === "true"
const press = (agent: AcpAgentInfo) => userEvent.click(nameOf(agent))
const heading = (name: string) =>
  screen.findByRole("heading", { level: 2, name })
const button = (name: string | RegExp) => screen.findByRole("button", { name })
const openTab = (name: string) =>
  userEvent.click(screen.getByRole("tab", { name }))
const shownTab = () => screen.getByRole("tab", { selected: true }).textContent

beforeEach(() => {
  vi.resetAllMocks()
  resetSourcesForTest()
  discardTexts()
  window.history.replaceState(null, "", "/settings/agents")
  vi.spyOn(console, "warn").mockImplementation(() => {})
  vi.spyOn(console, "error").mockImplementation(() => {})
  vi.mocked(acpListAgents).mockImplementation(async () => stored)
  vi.mocked(acpUpdateAgentEnv).mockImplementation(async (agentType, known) => {
    stored = stored.map((agent) =>
      agent.agent_type === agentType ? { ...agent, ...known } : agent
    )
    return 0
  })
  vi.mocked(acpReorderAgents).mockImplementation(async (order) => {
    stored = stored.map((agent) => ({
      ...agent,
      sort_order: order.indexOf(agent.agent_type),
    }))
  })
  vi.mocked(subscribeAgentReadiness).mockImplementation((listener) => {
    push = listener
    return () => {}
  })
})

afterEach(() => vi.restoreAllMocks())

describe("the list", () => {
  it("is all there is until an agent is opened", async () => {
    await show([GEMINI, GROK])
    expect(isOpen(GEMINI)).toBe(false)
    expect(isOpen(GROK)).toBe(false)
    expect(screen.queryByRole("tab")).toBeNull()
    expect(acpPreflight).not.toHaveBeenCalled()
  })

  it("says why the agents couldn't be read", async () => {
    vi.mocked(acpListAgents).mockRejectedValue(new Error("no answer"))
    render(page())
    expect(await screen.findByText("no answer")).toBeInTheDocument()
    expect(screen.queryByText("No agents.")).toBeNull()
  })

  it("turns an agent off without opening it, and looks at it again", async () => {
    await show([GEMINI, GROK])
    await userEvent.click(
      rowOf("gemini").getByRole("switch", { name: "Turn on Gemini CLI" })
    )
    expect(acpUpdateAgentEnv).toHaveBeenCalledWith("gemini", {
      enabled: false,
      env: {},
    })
    await waitFor(() =>
      expect(refreshAgentReadiness).toHaveBeenCalledWith("gemini")
    )
    await userEvent.click(await button("Not in use (1)"))
    expect(
      rowOf("gemini").getByRole("switch", { name: "Turn on Gemini CLI" })
    ).not.toBeChecked()
    expect(isOpen(GEMINI)).toBe(false)
    expect(acpReorderAgents).not.toHaveBeenCalled()
  })

  it("puts an agent that comes into use behind the others", async () => {
    await show([
      { ...CLINE, enabled: false, sort_order: 0 },
      { ...GEMINI, sort_order: 1 },
      { ...GROK, sort_order: 2 },
    ])
    await userEvent.click(await button("Not in use (1)"))
    await userEvent.click(
      rowOf("cline").getByRole("switch", { name: "Turn on Cline" })
    )
    await waitFor(() =>
      expect(acpReorderAgents).toHaveBeenCalledWith(["gemini", "grok", "cline"])
    )
  })

  it("says so when the guided setup can't be opened", async () => {
    vi.mocked(openWelcomePage).mockRejectedValue(new Error("no window"))
    await show([GEMINI])
    await userEvent.click(await button("Set up agents"))
    expect(openWelcomePage).toHaveBeenCalledWith({ section: "agents" })
    await waitFor(() => expect(toast.error).toHaveBeenCalledWith("no window"))
  })
})

describe("a row's button", () => {
  it("signs in to the account that is signed out", async () => {
    vi.mocked(listSources).mockResolvedValue([
      claude(
        [
          source("claude_code", { source_type: "own", enabled: false }),
          source("claude_code@work", { name: "Work" }),
        ],
        { next: { type: "no_source", why: { type: "sign_in_needed" } } }
      ),
    ])
    vi.mocked(listAgentReadiness).mockResolvedValue([
      ready("claude_code"),
      needsSignIn("claude_code@work"),
    ])
    await show([CLAUDE])
    await userEvent.click(await button("Sign in: Claude Code"))
    expect(screen.getByTestId("sign-in")).toHaveTextContent(
      "claude_code@work, Work"
    )
    expect(isOpen(CLAUDE)).toBe(false)
  })

  it("asks for another key where there is no sign-in, and looks again", async () => {
    const id = "claude_code@zhipu"
    vi.mocked(listSources).mockResolvedValue([
      claude([source(id, { source_type: "provider", key_hint: "a1b2" })], {
        next: { type: "no_source", why: { type: "sign_in_needed" } },
      }),
    ])
    vi.mocked(listAgentReadiness).mockResolvedValue([
      ready("claude_code"),
      needsSignIn(id),
    ])
    await show([CLAUDE])
    await userEvent.click(await button("Change the key: Claude Code"))
    expect(screen.queryByTestId("sign-in")).toBeNull()
    expect(refreshAgentReadiness).not.toHaveBeenCalled()
    await userEvent.click(await button(`save the key of ${id}`))
    expect(refreshAgentReadiness).toHaveBeenCalledExactlyOnceWith(id)
  })

  it("adds the first connection", async () => {
    vi.mocked(listSources).mockResolvedValue([claude([])])
    await show([CLAUDE])
    await userEvent.click(await button("Connect: Claude Code"))
    expect(screen.getByTestId("connect")).toHaveTextContent("claude_code")
  })

  it("installs an agent, which then goes behind the others", async () => {
    vi.mocked(listAgentReadiness).mockResolvedValue([notInstalled("open_code")])
    await show([OPENCODE, { ...GEMINI, sort_order: 1 }])
    await userEvent.click(await button("Not in use (1)"))
    await userEvent.click(await button("Install: OpenCode"))
    expect(screen.getByTestId("install")).toHaveTextContent("open_code")

    act(() => push(readinessFor("open_code", "installing")))
    await waitFor(() =>
      expect(acpReorderAgents).toHaveBeenCalledWith(["gemini", "open_code"])
    )
  })

  // The backend has no plan of such an install to ask about.
  it("installs an agent that runs through uv at once, and shows how it goes", async () => {
    vi.mocked(listAgentReadiness).mockResolvedValue([
      notInstalled("custom:goose"),
    ])
    const goose = {
      ...GOOSE,
      distribution_type: "uvx",
      registry_version: "1.2.0",
      installed_version: null,
    } as const
    await show([goose])
    await userEvent.click(await button("Install: Goose"))
    expect(acpPrepareNpxAgent).toHaveBeenCalledWith(
      "custom:goose",
      "1.2.0",
      expect.any(String),
      false,
      null
    )
    expect(screen.queryByTestId("install")).toBeNull()
    expect(await heading("Goose")).toBeInTheDocument()
    expect(shownTab()).toBe("Version")
  })

  it("tries again what was asked for: Codeg's copy in place of another", async () => {
    vi.mocked(listAgentReadiness).mockResolvedValue([
      {
        ...ready("claude_code"),
        launch: { type: "blocked", reason: "too_old" },
        install: { type: "failed", log: "no network" },
        fix: "use_managed",
        source: { origin: "mine", path: "/usr/local/bin/claude" },
      },
    ])
    await show([CLAUDE])
    await userEvent.click(await button("Retry: Claude Code"))
    expect(applyReadinessFix).toHaveBeenCalledWith("claude_code", "use_managed")
    expect(screen.queryByTestId("install")).toBeNull()
  })

  it("gets what an agent runs on, and shows what comes of it", async () => {
    vi.mocked(listAgentReadiness).mockResolvedValue([
      {
        ...ready("gemini"),
        launch: { type: "blocked", reason: "needs_runtime" },
        fix: "install_runtime",
      },
    ])
    await show([GEMINI])
    await userEvent.click(await button("Install: Gemini CLI"))
    expect(applyReadinessFix).toHaveBeenCalledWith("gemini", "install_runtime")
    expect(await heading("Gemini CLI")).toBeInTheDocument()
    expect(shownTab()).toBe("Version")
  })
})

describe("upgrading", () => {
  const behind = { registry_version: "2.0.0", installed_version: "1.0.0" }
  const installing = { type: "installing", upgrading: true } as const
  const of = (agentType: AgentType, install: ReadinessSnapshot["install"]) => ({
    ...ready(agentType),
    install,
  })
  const tell = (...snapshots: ReadinessSnapshot[]) =>
    act(async () => snapshots.forEach((snapshot) => push(snapshot)))

  it("takes all of them with one click, and says how far that is", async () => {
    vi.mocked(listAgentReadiness).mockResolvedValue([
      {
        ...ready("claude_code"),
        source: { origin: "mine", path: "/usr/local/bin/claude" },
        advisories: [{ type: "update_available", version: "3.0.0" }],
      },
    ])
    await show([
      { ...GEMINI, ...behind },
      { ...GROK, ...behind },
      { ...CLINE, ...behind, enabled: false },
      { ...CLAUDE, distribution_type: "native", sort_order: 4 },
    ])
    await userEvent.click(await button(/^Upgrade all\s*2$/))
    expect(upgradeAgents).toHaveBeenCalledTimes(1)
    expect(upgradeAgents).toHaveBeenCalledWith(["gemini", "grok"])

    await tell(of("gemini", installing), of("grok", { type: "queued" }))
    expect(await button(/^Upgrading\s*2$/)).toBeDisabled()
    expect(rowOf("gemini").getByText("Upgrading to 2.0.0…")).toBeInTheDocument()
    expect(rowOf("grok").getByText("Waiting to upgrade")).toBeInTheDocument()

    await tell(of("gemini", { type: "idle" }), of("grok", installing))
    expect(await button(/^Upgrading\s*1$/)).toBeDisabled()
    expect(rowOf("gemini").queryByText(/Upgrade to/)).toBeNull()
    expect(toast.success).not.toHaveBeenCalled()

    // The user's own copy is theirs to update.
    await tell(of("grok", { type: "idle" }))
    expect(toast.success).toHaveBeenCalledTimes(1)
    expect(toast.success).toHaveBeenCalledWith("2 agents upgraded", {
      description: expect.stringContaining("Claude Code"),
    })
    expect(screen.queryByRole("button", { name: /^Upgrad(e all|ing)/ })).toBe(
      null
    )
  })

  it("goes on without the page, which says how one ended when it is there", async () => {
    vi.mocked(listAgentReadiness).mockResolvedValue([
      of("gemini", installing),
      of("grok", { type: "queued" }),
    ])
    await show([
      { ...GEMINI, ...behind },
      { ...GROK, ...behind },
    ])
    expect(await button(/^Upgrading\s*2$/)).toBeDisabled()

    await tell(
      of("gemini", { type: "failed", log: "no space left" }),
      of("grok", installing)
    )
    expect(toast.error).toHaveBeenCalledTimes(1)
    expect(toast.error).toHaveBeenCalledWith(
      expect.stringContaining("Gemini CLI"),
      { description: "no space left" }
    )
    // It is there to try again, beside those under way.
    expect(await button("Upgrade to 2.0.0: Gemini CLI")).toBeEnabled()

    await tell(of("grok", { type: "idle" }))
    expect(toast.success).toHaveBeenCalledTimes(1)
    expect(toast.success).toHaveBeenCalledWith(
      expect.stringContaining("Grok"),
      expect.anything()
    )
  })

  it("says nothing of one that was removed before its turn", async () => {
    await show([
      { ...GEMINI, ...behind },
      { ...GROK, ...behind },
    ])
    await tell(of("gemini", installing), of("grok", { type: "queued" }))
    await tell(of("grok", { type: "idle" }))
    await tell(of("gemini", { type: "idle" }))
    expect(toast.success).toHaveBeenCalledTimes(1)
    expect(toast.success).toHaveBeenCalledWith(
      expect.stringContaining("Gemini CLI"),
      expect.anything()
    )
    expect(rowOf("grok").getByText("Upgrade to 2.0.0")).toBeInTheDocument()
  })

  it("hears how it ended after the connection was gone", async () => {
    await show([{ ...GEMINI, ...behind }])
    await tell(of("gemini", installing))
    vi.mocked(listAgentReadiness).mockResolvedValue([
      of("gemini", { type: "idle" }),
    ])
    await act(async () => connection.back.forEach((back) => back()))
    await waitFor(() => expect(toast.success).toHaveBeenCalledTimes(1))
    expect(rowOf("gemini").queryByText(/Upgrad/)).toBeNull()
  })

  it("is asked for one agent by its link", async () => {
    await show([
      { ...GEMINI, ...behind },
      { ...GROK, ...behind },
    ])
    vi.mocked(upgradeAgents).mockRejectedValueOnce(new Error("offline"))
    await userEvent.click(await button("Upgrade to 2.0.0: Grok"))
    expect(upgradeAgents).toHaveBeenCalledWith(["grok"])
    await waitFor(() =>
      expect(toast.error).toHaveBeenCalledWith(
        expect.stringContaining("Grok"),
        { description: "offline" }
      )
    )
  })

  it("shows what it prints, and nothing else of the agent is done then", async () => {
    await show([
      { ...GEMINI, ...behind },
      { ...GROK, ...behind },
    ])
    await press(GEMINI)
    await tell(of("gemini", installing))
    act(() => {
      print({ task_id: "readiness-install/gemini/1", kind: "started" })
      print({
        task_id: "readiness-install/gemini/1",
        kind: "log",
        payload: "$ npm install",
      })
    })
    expect(screen.getByRole("log")).toHaveTextContent("$ npm install")

    // They look the same, and say why they do nothing now.
    await userEvent.click(await button("Uninstall"))
    expect(toast.info).toHaveBeenCalledTimes(1)
    expect(screen.queryByRole("alertdialog")).toBeNull()
    await userEvent.click(await button("Custom install"))
    expect(toast.info).toHaveBeenCalledTimes(2)
    expect(screen.queryByRole("dialog", { name: /version/i })).toBeNull()

    // Another agent's upgrade waits for it by itself.
    await userEvent.click(await button("Upgrade to 2.0.0: Grok"))
    expect(upgradeAgents).toHaveBeenCalledWith(["grok"])
  })

  it("has nothing else installed meanwhile", async () => {
    vi.mocked(listAgentReadiness).mockResolvedValue([
      of("gemini", installing),
      notInstalled("antigravity"),
    ])
    await show([
      { ...GEMINI, ...behind },
      { ...ANTIGRAVITY, sort_order: 1 },
    ])
    await userEvent.click(await button("Not in use (1)"))
    await userEvent.click(await button("Install: Google Antigravity"))
    expect(toast.info).toHaveBeenCalledTimes(1)
    expect(screen.queryByTestId("install")).toBeNull()
  })

  it("isn't offered when there is nothing newer", async () => {
    await show([GEMINI])
    expect(screen.queryByRole("button", { name: /^Upgrade all/ })).toBeNull()
  })
})

describe("an agent's menu", () => {
  const openMenu = ({ agent_type: agentType, name }: AcpAgentInfo) =>
    userEvent.click(
      rowOf(agentType).getByRole("button", { name: `More for ${name}` })
    )
  const choose = async (agent: AcpAgentInfo, item: string) => {
    await openMenu(agent)
    await userEvent.click(await screen.findByRole("menuitem", { name: item }))
  }
  const items = async () =>
    (await screen.findAllByRole("menuitem")).map((item) => item.textContent)

  it("has what can be done with it now", async () => {
    vi.mocked(listAgentReadiness).mockResolvedValue([notInstalled("open_code")])
    await show([GEMINI, GROK, GOOSE, OPENCODE])
    await openMenu(GROK)
    expect(await items()).toEqual([
      "Open settings",
      "Re-detect",
      "Move to the top",
      "Uninstall",
    ])
    await userEvent.keyboard("{Escape}")

    // The first is at the top already.
    await openMenu(GEMINI)
    expect(await items()).not.toContain("Move to the top")
    await userEvent.keyboard("{Escape}")

    await openMenu(GOOSE)
    expect((await items()).slice(-2)).toEqual(["Edit agent", "Remove agent"])
    await userEvent.keyboard("{Escape}")

    await userEvent.click(await button("Not in use (1)"))
    await openMenu(OPENCODE)
    expect(await items()).toEqual(["Open settings", "Re-detect"])
  })

  it("removes none while a package is changed or waits for that", async () => {
    vi.mocked(listAgentReadiness).mockResolvedValue([
      { ...ready("grok"), install: { type: "queued" } },
    ])
    await show([GEMINI, GROK, GOOSE])
    for (const [agent, item] of [
      [GEMINI, "Uninstall"],
      [GROK, "Uninstall"],
      [GOOSE, "Remove agent"],
    ] as const) {
      await openMenu(agent)
      expect(
        await screen.findByRole("menuitem", { name: item })
      ).toHaveAttribute("aria-disabled", "true")
      await userEvent.keyboard("{Escape}")
    }
  })

  it("moves it to the top", async () => {
    await show([GEMINI, GROK, CLINE])
    await choose(CLINE, "Move to the top")
    await waitFor(() =>
      expect(acpReorderAgents).toHaveBeenCalledWith(["cline", "gemini", "grok"])
    )
  })

  it("detects it again without opening it", async () => {
    await show([GEMINI])
    await choose(GEMINI, "Re-detect")
    expect(refreshAgentReadiness).toHaveBeenCalledWith("gemini")
    // Its checks run once it is looked at.
    expect(acpPreflight).not.toHaveBeenCalled()
    expect(isOpen(GEMINI)).toBe(false)
  })

  it("asks before a program of the user's updates itself", async () => {
    const kiro = agentInfo({
      agent_type: "kiro",
      name: "Kiro",
      distribution_type: "system",
      supports_self_update: true,
    })
    await show([kiro])
    await choose(kiro, "Upgrade with its own installer")
    const question = within(await screen.findByRole("alertdialog"))
    expect(question.getByText("Upgrade Kiro?")).toBeInTheDocument()
    expect(acpUpdateSystemAgent).not.toHaveBeenCalled()
    await userEvent.click(question.getByRole("button", { name: "Upgrade" }))
    await waitFor(() =>
      expect(acpUpdateSystemAgent).toHaveBeenCalledWith(
        "kiro",
        expect.any(String)
      )
    )
    // What it prints is there.
    expect(await heading("Kiro")).toBeInTheDocument()
    expect(shownTab()).toBe("Version")
  })

  it("uninstalls it once that was confirmed", async () => {
    await show([GEMINI])
    await choose(GEMINI, "Uninstall")
    const question = within(await screen.findByRole("alertdialog"))
    expect(question.getByText("Uninstall Gemini CLI?")).toBeInTheDocument()
    expect(acpUninstallAgent).not.toHaveBeenCalled()
    await userEvent.click(
      question.getByRole("button", { name: "Confirm Uninstall" })
    )
    await waitFor(() =>
      expect(acpUninstallAgent).toHaveBeenCalledWith(
        "gemini",
        expect.any(String)
      )
    )
  })

  it("removes an agent the user added, and closes its settings", async () => {
    vi.mocked(acpDeleteCustomAgent).mockImplementation(async () => {
      stored = [GEMINI]
    })
    await show([GEMINI, GOOSE])
    await press(GOOSE)
    await choose(GOOSE, "Remove agent")
    const question = within(await screen.findByRole("alertdialog"))
    await userEvent.click(
      question.getByRole("button", { name: "Remove agent" })
    )
    await waitFor(() =>
      expect(
        document.querySelector('[data-agent-type="custom:goose"]')
      ).toBeNull()
    )
    expect(acpDeleteCustomAgent).toHaveBeenCalledWith("goose", false)
    expect(toast.success).toHaveBeenCalledWith("Removed Goose")
    expect(isOpen(GEMINI)).toBe(false)
  })
})

describe("an agent's settings", () => {
  it("open with a click on its row and close with another", async () => {
    await show([GEMINI, GROK])
    await press(GEMINI)
    expect(await heading("Gemini CLI")).toBeInTheDocument()
    expect(isOpen(GEMINI)).toBe(true)
    expect(screen.getAllByRole("tab").map((tab) => tab.textContent)).toEqual([
      "Version",
      "Connections",
      "Defaults",
      "Instructions",
      "Tools",
      "Advanced",
    ])
    expect(screen.getByText("Version 1.0.0")).toBeInTheDocument()

    await press(GROK)
    expect(await heading("Grok")).toBeInTheDocument()
    await press(GROK)
    expect(isOpen(GROK)).toBe(false)
  })

  it("start at the first part of each agent", async () => {
    await show([GEMINI, GROK])
    await press(GEMINI)
    await openTab("Advanced")
    await press(GROK)
    expect(shownTab()).toBe("Version")
  })

  it("start at the connections of one that has nothing to run on", async () => {
    vi.mocked(listSources).mockResolvedValue([claude([])])
    await show([CLAUDE])
    await button("Connect: Claude Code")
    await press(CLAUDE)
    expect(screen.getByTestId("connections")).toHaveTextContent(
      "all of claude_code"
    )
  })

  it("show the connections for a click on one, open or not", async () => {
    vi.mocked(listSources).mockResolvedValue([
      claude([source("claude_code@work", { name: "Work" })]),
    ])
    await show([CLAUDE])
    await userEvent.click(await button("Work: Claude Code"))
    expect(await heading("Claude Code")).toBeInTheDocument()
    expect(shownTab()).toBe("Connections")

    await openTab("Advanced")
    await userEvent.click(await button("Work: Claude Code"))
    expect(isOpen(CLAUDE)).toBe(true)
    expect(shownTab()).toBe("Connections")
  })

  it("turn the agent off", async () => {
    await show([GEMINI])
    await press(GEMINI)
    const panel = within(screen.getByRole("tabpanel"))
    await userEvent.click(
      panel.getByRole("switch", { name: "Turn on Gemini CLI" })
    )
    expect(acpUpdateAgentEnv).toHaveBeenCalledWith("gemini", {
      enabled: false,
      env: {},
    })
  })

  it("lead from a connection to the agent's own models", async () => {
    await show([GEMINI])
    await press(GEMINI)
    await openTab("Connections")
    await userEvent.click(await button("Its models"))
    expect(shownTab()).toBe("Defaults")
    await waitFor(() =>
      expect(document.getElementById(OWN_MODELS_ID)).toHaveFocus()
    )
  })

  it("run the checks once, and again when an install is over", async () => {
    await show([GEMINI, GROK])
    await press(GEMINI)
    await waitFor(() => expect(acpPreflight).toHaveBeenCalledTimes(1))
    expect(acpPreflight).toHaveBeenLastCalledWith("gemini", false)
    await press(GROK)
    await press(GEMINI)
    expect(vi.mocked(acpPreflight).mock.calls).toEqual([
      ["gemini", false],
      ["grok", false],
    ])

    act(() => push(readinessFor("gemini", "installing")))
    expect(acpPreflight).toHaveBeenCalledTimes(2)
    act(() => push(ready("gemini")))
    await waitFor(() => expect(acpPreflight).toHaveBeenCalledTimes(3))
    expect(acpPreflight).toHaveBeenLastCalledWith("gemini", true)
  })
})

describe("text that isn't saved", () => {
  const field = () => screen.getByLabelText("System Instructions")
  const typeSomething = async () => {
    await press(GEMINI)
    await openTab("Instructions")
    fireEvent.change(field(), { target: { value: "# Typed" } })
  }
  const answer = async (name: string) => {
    const question = await screen.findByRole("alertdialog", {
      name: "Unsaved text",
    })
    await userEvent.click(within(question).getByRole("button", { name }))
  }

  it("is asked about before another agent takes its place", async () => {
    await show([GEMINI, GROK])
    await typeSomething()
    await press(GROK)
    await answer("Stay")
    expect(isOpen(GEMINI)).toBe(true)
    expect(field()).toHaveValue("# Typed")

    await press(GROK)
    await answer("Discard changes")
    expect(await heading("Grok")).toBeInTheDocument()
    await press(GEMINI)
    await openTab("Instructions")
    expect(field()).toHaveValue("# As stored")
  })

  it("is asked about before the settings close", async () => {
    await show([GEMINI])
    await typeSomething()
    await press(GEMINI)
    await answer("Discard changes")
    await waitFor(() => expect(isOpen(GEMINI)).toBe(false))
  })

  it("stays when another part is looked at", async () => {
    await show([GEMINI])
    await typeSomething()
    await openTab("Connections")
    expect(screen.queryByRole("alertdialog")).toBeNull()
    await openTab("Instructions")
    expect(field()).toHaveValue("# Typed")
  })

  it("keeps the window from closing without a word", async () => {
    const leave = () => {
      const event = new Event("beforeunload", { cancelable: true })
      window.dispatchEvent(event)
      return event.defaultPrevented
    }
    await show([GEMINI])
    expect(leave()).toBe(false)
    await typeSomething()
    expect(leave()).toBe(true)
    fireEvent.change(field(), { target: { value: "# As stored" } })
    expect(leave()).toBe(false)
  })
})

describe("a link", () => {
  it("opens its agent and connection once, and leaves the address", async () => {
    window.history.replaceState(
      null,
      "",
      "/settings/agents?agent=grok&source=grok%40work&tab=1"
    )
    await show([GEMINI, GROK])
    expect(await heading("Grok")).toBeInTheDocument()
    expect(screen.getByTestId("connections")).toHaveTextContent("grok@work")
    expect(window.location.search).toBe("?tab=1")

    await press(GEMINI)
    expect(await heading("Gemini CLI")).toBeInTheDocument()
    expect(shownTab()).toBe("Version")
  })

  // It comes from a conversation, about what that runs on.
  it("to an agent alone shows its connections, unless its program is the problem", async () => {
    window.history.replaceState(null, "", "/settings/agents?agent=gemini")
    const { unmount } = await show([GEMINI])
    expect(await heading("Gemini CLI")).toBeInTheDocument()
    await waitFor(() => expect(shownTab()).toBe("Connections"))
    unmount()

    vi.mocked(listAgentReadiness).mockResolvedValue([notInstalled("open_code")])
    window.history.replaceState(null, "", "/settings/agents?agent=open_code")
    await show([OPENCODE])
    expect(await heading("OpenCode")).toBeInTheDocument()
    await waitFor(() => expect(shownTab()).toBe("Version"))
  })

  it("to an agent that isn't there opens nothing", async () => {
    window.history.replaceState(null, "", "/settings/agents?agent=custom:gone")
    await show([GEMINI])
    await waitFor(() => expect(window.location.search).toBe(""))
    expect(isOpen(GEMINI)).toBe(false)
  })
})

describe("with an owner that keeps what is open", () => {
  it("shows what it is given and asks for the rest", async () => {
    const onSelectAgent = vi.fn()
    window.history.replaceState(null, "", "/mobile?agent=grok")
    const { rerender } = await show([GEMINI, GROK], {
      selectedAgentType: "gemini",
      onSelectAgent,
    })
    expect(await heading("Gemini CLI")).toBeInTheDocument()
    // The address is the owner's too.
    expect(window.location.search).toBe("?agent=grok")

    await press(GROK)
    expect(onSelectAgent).toHaveBeenLastCalledWith("grok")
    expect(isOpen(GEMINI)).toBe(true)
    rerender(page({ selectedAgentType: "grok", onSelectAgent }))
    expect(await heading("Grok")).toBeInTheDocument()

    await press(GROK)
    expect(onSelectAgent).toHaveBeenLastCalledWith(null)
  })

  it("asks about unsaved text before it asks for another agent", async () => {
    const onSelectAgent = vi.fn()
    await show([GEMINI, GROK], { selectedAgentType: "gemini", onSelectAgent })
    await openTab("Instructions")
    fireEvent.change(screen.getByLabelText("System Instructions"), {
      target: { value: "# Typed" },
    })
    await press(GROK)
    const question = await screen.findByRole("alertdialog")
    expect(onSelectAgent).not.toHaveBeenCalled()
    await userEvent.click(
      within(question).getByRole("button", { name: "Discard changes" })
    )
    expect(onSelectAgent).toHaveBeenCalledWith("grok")
  })

  it("hands it the connection whose details are open", async () => {
    const onSelectSource = vi.fn()
    const props = { selectedAgentType: "gemini" as const, onSelectSource }
    const { rerender } = await show([GEMINI], props)
    await userEvent.click(await button("Work"))
    expect(onSelectSource).toHaveBeenLastCalledWith("gemini@work")
    expect(screen.getByTestId("connections")).toHaveTextContent("all of gemini")

    rerender(page({ ...props, selectedSource: "gemini@work" }))
    expect(screen.getByTestId("connections")).toHaveTextContent("gemini@work")
    // It is among the connections: another tab leaves it.
    await openTab("Advanced")
    expect(onSelectSource).toHaveBeenLastCalledWith(null)
  })

  it("hands a layout the parts, and keeps the settings while they close", async () => {
    let parts!: AgentSettingsParts
    const renderLayout = (given: AgentSettingsParts) => {
      parts = given
      return (
        <>
          {given.list}
          {given.detail?.content}
          {given.dialogs}
        </>
      )
    }
    await show([GEMINI, GROK], { renderLayout })
    expect(parts).toMatchObject({
      loading: false,
      error: null,
      agents: [
        { agentType: "gemini", name: "Gemini CLI" },
        { agentType: "grok", name: "Grok" },
      ],
      selected: null,
      detail: null,
    })

    act(() => parts.select("grok"))
    expect(parts.selected).toBe("grok")
    expect(parts.detail).toMatchObject({ agentType: "grok", name: "Grok" })
    expect(await heading("Grok")).toBeInTheDocument()

    act(() => parts.select(null))
    expect(parts.selected).toBeNull()
    expect(parts.detail?.name).toBe("Grok")
  })
})

describe("the newest release", () => {
  const OFFER = /^Upgrade to unreviewed latest /
  const lookups = () =>
    vi
      .mocked(acpFetchAgentLatestRelease)
      .mock.calls.map(([agentType]) => agentType)

  it("is asked for on each visit, not when the agent's details change", async () => {
    vi.mocked(acpFetchAgentLatestRelease).mockResolvedValue(null)
    // What the checks find replaces the agent in the list.
    vi.mocked(acpDetectAgentLocalVersion).mockResolvedValue("1.0.1")
    vi.mocked(acpGetAgentStatus).mockRejectedValue(new Error("no status"))
    vi.mocked(acpPreflight).mockRejectedValue(new Error("no checks"))
    await show([GEMINI, GROK])
    await press(GEMINI)
    expect(await rowOf("gemini").findByText("1.0.1")).toBeInTheDocument()
    expect(lookups()).toEqual(["gemini"])

    await press(GROK)
    await press(GEMINI)
    expect(lookups()).toEqual(["gemini", "grok", "gemini"])
  })

  it("keeps an answer to the visit that asked", async () => {
    let answerFirst!: (release: AgentLatestRelease) => void
    vi.mocked(acpFetchAgentLatestRelease)
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            answerFirst = resolve
          })
      )
      .mockResolvedValue(null)
    await show([GEMINI, GROK])
    await press(GEMINI)
    await press(GROK)
    await press(GEMINI)
    await act(async () => answerFirst({ version: "1.1.0" }))
    expect(screen.queryByRole("button", { name: OFFER })).toBeNull()
  })

  it("offers nothing, and says nothing, when it can't be asked", async () => {
    vi.mocked(acpFetchAgentLatestRelease).mockRejectedValue(
      new Error("offline")
    )
    await show([GEMINI])
    await press(GEMINI)
    expect(screen.getByText("Version 1.0.0")).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: OFFER })).toBeNull()
    expect(toast.error).not.toHaveBeenCalled()
  })

  it("is installed once that was confirmed", async () => {
    vi.mocked(acpFetchAgentLatestRelease).mockResolvedValue({
      version: "1.1.0",
    })
    await show([GEMINI])
    await press(GEMINI)
    await userEvent.click(await button("Upgrade to unreviewed latest 1.1.0"))
    let question = within(await screen.findByRole("alertdialog"))
    expect(
      question.getByText("Upgrade Gemini CLI to unreviewed 1.1.0?")
    ).toBeInTheDocument()
    expect(
      question.getByText(/reinstall the recommended version 1\.0\.0\./)
    ).toBeInTheDocument()
    await userEvent.click(question.getByRole("button", { name: "Cancel" }))
    expect(acpPrepareNpxAgent).not.toHaveBeenCalled()

    await userEvent.click(await button("Upgrade to unreviewed latest 1.1.0"))
    question = within(await screen.findByRole("alertdialog"))
    await userEvent.click(question.getByRole("button", { name: "Upgrade" }))
    await waitFor(() =>
      expect(acpPrepareNpxAgent).toHaveBeenCalledWith(
        "gemini",
        "1.0.0",
        expect.any(String),
        true,
        "1.1.0"
      )
    )
  })

  it("replaces a downloaded program", async () => {
    vi.mocked(acpFetchAgentLatestRelease).mockResolvedValue({
      version: "2.1.0",
    })
    vi.mocked(acpClearBinaryCache).mockResolvedValue(undefined)
    await show([ANTIGRAVITY])
    await press(ANTIGRAVITY)
    await userEvent.click(await button("Upgrade to unreviewed latest 2.1.0"))
    const question = within(await screen.findByRole("alertdialog"))
    await userEvent.click(question.getByRole("button", { name: "Upgrade" }))
    await waitFor(() =>
      expect(acpDownloadAgentBinary).toHaveBeenCalledWith(
        "antigravity",
        expect.any(String),
        "2.1.0"
      )
    )
    expect(acpClearBinaryCache).toHaveBeenCalledWith("antigravity")
  })
})
