/**
 * The agents page as DESIGN §8.5 lays it out: rows read the readiness
 * snapshot and offer its one fix; an agent's details are the registry's
 * sections in their fixed order, Advanced folded; one save bar stores the
 * whole draft, and leaving an agent (or the window) with unsaved changes
 * asks first.
 */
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
import type { ReactNode } from "react"
import { toast } from "sonner"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import {
  acpListAgents,
  acpPreflight,
  acpUpdateAgentConfig,
  acpUpdateAgentEnv,
  listModelProviders,
} from "@/lib/api"
import type { AcpAgentInfo, AgentType } from "@/lib/types"

import { AcpAgentSettings } from "./acp-agent-settings"

vi.mock("@/lib/api", async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>()
  // Every function is stubbed so nothing here can reach the real transport;
  // the calls a test does not set up never settle.
  return Object.fromEntries(
    Object.entries(actual).map(([name, value]) => [
      name,
      typeof value === "function" ? vi.fn(() => new Promise(() => {})) : value,
    ])
  )
})
vi.mock("next/navigation", () => {
  const params = new URLSearchParams()
  return { useSearchParams: () => params }
})
vi.mock("sonner", () => ({
  toast: {
    success: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    warning: vi.fn(),
  },
}))
// What the readiness calls (B7) answer, the fixes they were asked for, and
// who listens to the snapshots they push.
const readiness = vi.hoisted(() => ({
  snapshots: [] as unknown[],
  applied: [] as unknown[][],
  refreshed: [] as unknown[],
  listeners: [] as ((value: unknown) => void)[],
}))
vi.mock("@/lib/api/agent-readiness", () => ({
  listAgentReadiness: vi.fn(async () => readiness.snapshots),
  refreshAgentReadiness: vi.fn(async (instance?: unknown) => {
    readiness.refreshed.push(instance)
    return []
  }),
  applyReadinessFix: vi.fn((instance: unknown, fix: unknown) => {
    readiness.applied.push([instance, fix])
    return new Promise(() => {})
  }),
  subscribeAgentReadiness: vi.fn((listener: (value: unknown) => void) => {
    readiness.listeners.push(listener)
    return () => {
      readiness.listeners = readiness.listeners.filter(
        (other) => other !== listener
      )
    }
  }),
}))
const welcome = vi.hoisted(() => ({
  opened: [] as unknown[],
  failure: null as Error | null,
}))
vi.mock("@/lib/api/onboarding", () => ({
  openWelcomePage: async (target: unknown) => {
    welcome.opened.push(target)
    if (welcome.failure) throw welcome.failure
  },
}))
vi.mock("@/components/agents/sign-in", async () => {
  const { createElement } = await import("react")
  return {
    AgentSignInDialog: ({
      instance,
      open,
    }: {
      instance: string
      open: boolean
    }) =>
      open
        ? createElement("div", {
            role: "dialog",
            "aria-label": `Sign in to ${instance}`,
          })
        : null,
  }
})
// The fixes that explain themselves first open C6's dialogs (their own
// tests cover what they say and do); here only which one opened counts, and
// that the install's own progress lives as long as its dialog does.
vi.mock(
  "@/components/settings/agents/install/agent-install-dialog",
  async () => {
    const { createElement, useState } = await import("react")
    return {
      AgentInstallDialog: function AgentInstallDialog({
        instance,
        open,
      }: {
        instance: string
        open: boolean
      }) {
        const [started, setStarted] = useState(false)
        if (!open) return null
        return createElement(
          "div",
          { role: "dialog", "aria-label": `Install ${instance}` },
          started
            ? createElement("p", null, "Installing: 40%")
            : createElement(
                "button",
                { type: "button", onClick: () => setStarted(true) },
                "Start the install"
              )
        )
      },
    }
  }
)
vi.mock(
  "@/components/settings/agents/install/choose-binary-dialog",
  async () => {
    const { createElement } = await import("react")
    return {
      ChooseBinaryDialog: ({
        instance,
        open,
      }: {
        instance: string
        open: boolean
      }) =>
        open
          ? createElement("div", {
              role: "dialog",
              "aria-label": `Choose a binary for ${instance}`,
            })
          : null,
    }
  }
)
// Adding a custom agent is one way the page reloads its list.
vi.mock("@/components/settings/add-custom-agent-dialog", async () => {
  const { createElement } = await import("react")
  return {
    AddCustomAgentDialog: ({
      open,
      onAdded,
    }: {
      open: boolean
      onAdded?: () => void
    }) =>
      open
        ? createElement(
            "button",
            { type: "button", onClick: () => onAdded?.() },
            "Custom agent added"
          )
        : null,
  }
})
vi.mock("@/components/settings/agents/accounts", () => ({
  AgentAccountsSection: () => null,
}))
vi.mock("@/components/settings/agents/sections/trust", () => ({
  AgentTrustSection: () => null,
}))

function agent(overrides: Partial<AcpAgentInfo>): AcpAgentInfo {
  return {
    agent_type: "gemini",
    skills_capable: true,
    registry_id: "gemini",
    registry_version: "0.60.0",
    supports_custom_version: true,
    name: "Gemini CLI",
    description: "",
    available: true,
    distribution_type: "npx",
    is_acp_adapter: false,
    custom_source: null,
    enabled: true,
    sort_order: 0,
    installed_version: "0.60.0",
    host_tools_agent_mode: false,
    env: {},
    config_json: null,
    config_file_path: null,
    system_instructions_file_path: "/home/u/.gemini/GEMINI.md",
    system_instructions_content: "# Saved",
    codex_auth_json: null,
    cline_secrets_json: null,
    codex_config_toml: null,
    codex_model_catalog: null,
    codex_sandbox_settings: null,
    grok_config_toml: null,
    grok_settings: null,
    hermes_config_yaml: null,
    cursor_cli_config_json: null,
    cursor_settings: null,
    model_provider_id: null,
    icon_url: null,
    ...overrides,
  }
}

const GEMINI = agent({ env: { KEEP: "1" } })
const GROK = agent({
  agent_type: "grok",
  registry_id: "grok-build",
  registry_version: "1.0.41",
  name: "Grok",
  sort_order: 1,
  installed_version: "1.0.41",
  system_instructions_file_path: null,
  system_instructions_content: null,
})
const OPENCODE = agent({
  agent_type: "open_code",
  registry_id: "opencode",
  name: "OpenCode",
  sort_order: 2,
  installed_version: null,
  system_instructions_file_path: null,
  system_instructions_content: null,
})
const KIRO = agent({
  agent_type: "kiro",
  registry_id: "kiro-cli",
  name: "Kiro CLI",
  sort_order: 3,
  enabled: false,
  distribution_type: "system",
  system_instructions_file_path: null,
  system_instructions_content: null,
})

const SNAPSHOTS = [
  // Ready, with a sign-in Codeg can't tell: never shown as signed out.
  {
    instance: "gemini",
    launch: { type: "ready" },
    auth: "unknown",
    install: { type: "idle" },
  },
  {
    instance: "grok",
    launch: { type: "blocked", reason: "needs_sign_in" },
    auth: "signed_out",
    install: { type: "idle" },
    fix: "sign_in",
  },
  {
    instance: "open_code",
    launch: { type: "blocked", reason: "not_installed" },
    auth: "unknown",
    install: { type: "idle" },
    fix: "install",
  },
  {
    instance: "kiro",
    launch: { type: "blocked", reason: "disabled" },
    auth: "unknown",
    install: { type: "idle" },
    fix: "enable",
  },
]

const m = enMessages.AcpAgentSettings
// Testing Library folds the placeholder's line break into a space.
const ENV_PLACEHOLDER = /KEY1=VALUE1/

function Providers({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {children}
    </NextIntlClientProvider>
  )
}

function row(agentType: AgentType): HTMLElement {
  const element = document.querySelector<HTMLElement>(
    `[data-agent-type="${agentType}"]`
  )
  if (!element) throw new Error(`no list row for ${agentType}`)
  return element
}

/** The agent whose details are shown, by their heading. */
function shownAgent(): string | null {
  for (const name of ["Gemini CLI", "Grok", "OpenCode", "Kiro CLI"]) {
    if (screen.queryByRole("heading", { level: 3, name })) return name
  }
  return null
}

function sectionOrder(): (string | null)[] {
  return Array.from(document.querySelectorAll("[data-agent-section]"), (el) =>
    el.getAttribute("data-agent-section")
  )
}

async function renderPage(agents: AcpAgentInfo[] = [GEMINI, GROK]) {
  vi.mocked(acpListAgents).mockResolvedValue(agents)
  render(<AcpAgentSettings />, { wrapper: Providers })
  await screen.findByText(m.agentList)
  await waitFor(() => expect(shownAgent()).toBe(agents[0].name))
}

/** A snapshot the backend pushes, as its readiness event. */
function pushReadiness(snapshot: unknown) {
  act(() => {
    for (const listener of readiness.listeners) listener(snapshot)
  })
}

async function openAdvanced(user: ReturnType<typeof userEvent.setup>) {
  await user.click(
    screen.getByRole("button", { name: m.sections.advanced, expanded: false })
  )
}

beforeEach(() => {
  vi.resetAllMocks()
  readiness.snapshots = SNAPSHOTS
  readiness.applied = []
  readiness.refreshed = []
  readiness.listeners = []
  welcome.opened = []
  welcome.failure = null
  vi.spyOn(console, "warn").mockImplementation(() => {})
  vi.mocked(listModelProviders).mockResolvedValue([])
  vi.mocked(acpUpdateAgentEnv).mockResolvedValue(0)
  vi.mocked(acpUpdateAgentConfig).mockResolvedValue(0)
})

afterEach(() => {
  vi.restoreAllMocks()
})

describe("AcpAgentSettings — the list reads readiness", () => {
  it("opens the guided setup, and says why when it can't", async () => {
    const user = userEvent.setup()
    await renderPage([GEMINI])
    const setUp = screen.getByRole("button", { name: m.setUpAgents })

    await user.click(setUp)
    expect(welcome.opened).toEqual([{ section: "agents" }])
    expect(toast.error).not.toHaveBeenCalled()

    welcome.failure = new Error("no window")
    await user.click(setUp)
    await waitFor(() => expect(toast.error).toHaveBeenCalledWith("no window"))
  })

  it("shows each row's status and the one fix it offers", async () => {
    await renderPage([GEMINI, GROK, OPENCODE, KIRO])

    expect(await within(row("gemini")).findByText("Ready")).toBeTruthy()
    // Ready rows offer nothing; an unknown sign-in is never "signed out".
    expect(
      within(row("gemini")).queryAllByRole("button", { name: /: / })
    ).toHaveLength(0)
    expect(within(row("gemini")).queryByText(/sign/i)).toBeNull()

    expect(within(row("grok")).getByText("Needs sign-in")).toBeTruthy()
    expect(
      within(row("grok")).getByRole("button", { name: "Sign in: Grok" })
    ).toBeTruthy()
    expect(within(row("open_code")).getByText("Not installed")).toBeTruthy()
    expect(
      within(row("open_code")).getByRole("button", {
        name: "Install: OpenCode",
      })
    ).toBeTruthy()
    expect(within(row("kiro")).getByText("Off")).toBeTruthy()
    expect(
      within(row("kiro")).getByRole("button", { name: "Turn on: Kiro CLI" })
    ).toBeTruthy()
  })

  it("runs a row's fix without opening the agent", async () => {
    const user = userEvent.setup()
    await renderPage([GEMINI, GROK, OPENCODE, KIRO])
    await within(row("grok")).findByRole("button", { name: "Sign in: Grok" })

    // Sign in opens the sign-in dialog for that instance.
    await user.click(
      within(row("grok")).getByRole("button", { name: "Sign in: Grok" })
    )
    expect(
      await screen.findByRole("dialog", { name: "Sign in to grok" })
    ).toBeTruthy()

    // Install explains itself first: its dialog opens, and nothing is
    // installed until the user goes on from there.
    await user.click(
      within(row("open_code")).getByRole("button", {
        name: "Install: OpenCode",
      })
    )
    expect(
      await screen.findByRole("dialog", { name: "Install open_code" })
    ).toBeTruthy()
    expect(readiness.applied).toEqual([])

    // Turning on takes the enable switch's way, so the page follows.
    await user.click(
      within(row("kiro")).getByRole("button", { name: "Turn on: Kiro CLI" })
    )
    await waitFor(() =>
      expect(acpUpdateAgentEnv).toHaveBeenCalledWith(
        "kiro",
        expect.objectContaining({ enabled: true })
      )
    )
    await waitFor(() => expect(readiness.refreshed).toEqual(["kiro"]))

    // None of them opened another agent.
    expect(shownAgent()).toBe("Gemini CLI")
  })

  it("opens the binary chooser for a row that asks to choose one", async () => {
    readiness.snapshots = [
      ...SNAPSHOTS.filter((snapshot) => snapshot.instance !== "open_code"),
      {
        instance: "open_code",
        launch: { type: "blocked", reason: "broken" },
        auth: "unknown",
        install: { type: "idle" },
        fix: "choose_binary",
      },
    ]
    const user = userEvent.setup()
    await renderPage([GEMINI, GROK, OPENCODE, KIRO])

    await user.click(
      await within(row("open_code")).findByRole("button", {
        name: "Choose an installed binary…: OpenCode",
      })
    )
    expect(
      await screen.findByRole("dialog", {
        name: "Choose a binary for open_code",
      })
    ).toBeTruthy()
    // Neither the install dialog nor the backend's own fix ran instead.
    expect(
      screen.queryByRole("dialog", { name: "Install open_code" })
    ).toBeNull()
    expect(readiness.applied).toEqual([])
    expect(shownAgent()).toBe("Gemini CLI")
  })

  it("lets a native agent start another copy of its CLI", async () => {
    const pi = agent({
      agent_type: "pi",
      registry_id: "pi-acp",
      name: "Pi",
      distribution_type: "native",
      system_instructions_file_path: null,
      system_instructions_content: null,
    })
    const ready = {
      instance: "pi",
      launch: { type: "ready" },
      auth: "unknown",
      install: { type: "idle" },
      version: "0.60.0",
    }
    readiness.snapshots = [
      { ...ready, source: { origin: "mine", path: "/opt/pi/bin/pi" } },
    ]
    vi.mocked(acpListAgents).mockResolvedValue([pi])
    render(<AcpAgentSettings />, { wrapper: Providers })
    const user = userEvent.setup()
    const choose = await screen.findByRole("button", {
      name: "Choose an installed binary…",
    })

    // Their own copy: nothing to upgrade or remove.
    await user.click(screen.getByText("Version Status"))
    expect(
      screen.getByText(/Your own install at \/opt\/pi\/bin\/pi/)
    ).toBeTruthy()
    expect(screen.queryByRole("button", { name: "Uninstall" })).toBeNull()

    await user.click(screen.getByRole("button", { name: "Use Codeg's copy" }))
    expect(readiness.applied).toEqual([["pi", "use_managed"]])
    // Codeg's copy now: that button goes, and it can be uninstalled.
    pushReadiness({
      ...ready,
      source: { origin: "codeg", path: "/data/runtimes/pi" },
    })
    await waitFor(() =>
      expect(
        screen.queryByRole("button", { name: "Use Codeg's copy" })
      ).toBeNull()
    )
    expect(screen.getByRole("button", { name: "Uninstall" })).toBeTruthy()
    expect(choose).toBeTruthy()
  })

  it("gives a native agent whose copy was chosen its way back", async () => {
    const pi = agent({
      agent_type: "pi",
      registry_id: "pi-acp",
      name: "Pi",
      distribution_type: "native",
      system_instructions_file_path: null,
      system_instructions_content: null,
    })
    const found = {
      instance: "pi",
      launch: { type: "ready" },
      auth: "unknown",
      install: { type: "idle" },
      version: "0.60.0",
      source: { origin: "codeg", path: "/data/runtimes/pi" },
    }
    readiness.snapshots = [{ ...found, source_chosen: true }]
    vi.mocked(acpListAgents).mockResolvedValue([pi])
    render(<AcpAgentSettings />, { wrapper: Providers })
    const user = userEvent.setup()

    await user.click(
      await screen.findByRole("button", { name: "Detect automatically" })
    )
    expect(readiness.applied).toEqual([["pi", "use_automatic"]])
    // Codeg finds the copy itself now: nothing left to undo.
    pushReadiness(found)
    await waitFor(() =>
      expect(
        screen.queryByRole("button", { name: "Detect automatically" })
      ).toBeNull()
    )
    expect(
      screen.getByRole("button", { name: "Choose an installed binary…" })
    ).toBeTruthy()
  })

  it("turns the switch on with an install that turned the agent on", async () => {
    const missing = SNAPSHOTS[2]
    await renderPage([{ ...OPENCODE, enabled: false }])
    const enabled = () =>
      screen.getByRole("switch", { name: "OpenCode enable switch" })
    await waitFor(() =>
      expect(within(row("open_code")).getByText("Not installed")).toBeTruthy()
    )
    expect(enabled()).not.toBeChecked()

    // Found, and off: somebody installed it outside Codeg.
    pushReadiness({
      ...missing,
      launch: { type: "blocked", reason: "disabled" },
      fix: "enable",
    })
    expect(enabled()).not.toBeChecked()

    pushReadiness({ ...missing, install: { type: "installing" } })
    expect(enabled()).not.toBeChecked()
    pushReadiness({ ...missing, launch: { type: "checking" }, fix: undefined })
    await waitFor(() => expect(enabled()).toBeChecked())
  })

  it("checks the shown agent again once its install ends", async () => {
    await renderPage([GEMINI, GROK])
    await waitFor(() =>
      expect(acpPreflight).toHaveBeenCalledWith("gemini", undefined)
    )
    vi.mocked(acpPreflight).mockClear()
    const gemini = SNAPSHOTS[0]

    // The install's end comes as an event, with no dialog open: an install
    // that is still running, or another agent's, changes nothing.
    pushReadiness({ ...gemini, install: { type: "installing", progress: 40 } })
    pushReadiness({ ...SNAPSHOTS[1], install: { type: "installing" } })
    pushReadiness({ ...SNAPSHOTS[1], install: { type: "idle" } })
    expect(acpPreflight).not.toHaveBeenCalled()

    pushReadiness({ ...gemini, install: { type: "idle" } })
    await waitFor(() =>
      expect(acpPreflight).toHaveBeenCalledWith("gemini", true)
    )
    expect(acpPreflight).toHaveBeenCalledTimes(1)

    // A failed install ends it too.
    pushReadiness({ ...gemini, install: { type: "installing" } })
    pushReadiness({ ...gemini, install: { type: "failed", log: "no npm" } })
    await waitFor(() => expect(acpPreflight).toHaveBeenCalledTimes(2))
    expect(acpPreflight).toHaveBeenLastCalledWith("gemini", true)
  })

  it("keeps an install's dialog and its progress through a list reload", async () => {
    const user = userEvent.setup()
    await renderPage([GEMINI, GROK, OPENCODE, KIRO])

    await user.click(
      await within(row("open_code")).findByRole("button", {
        name: "Install: OpenCode",
      })
    )
    const dialog = await screen.findByRole("dialog", {
      name: "Install open_code",
    })
    await user.click(
      within(dialog).getByRole("button", { name: "Start the install" })
    )
    expect(within(dialog).getByText("Installing: 40%")).toBeTruthy()

    // Adding a custom agent reloads the list; the layout shows only its
    // spinner until the list is back.
    let finishReload: (agents: AcpAgentInfo[]) => void = () => {}
    vi.mocked(acpListAgents).mockReturnValueOnce(
      new Promise<AcpAgentInfo[]>((resolve) => {
        finishReload = resolve
      })
    )
    await user.click(screen.getByRole("button", { name: m.addCustomAgent }))
    await user.click(screen.getByRole("button", { name: "Custom agent added" }))
    expect(await screen.findByText(m.loadingAgents)).toBeTruthy()
    expect(document.querySelector('[data-agent-type="open_code"]')).toBeNull()

    // The dialog is the same one, its progress still there.
    const kept = screen.getByRole("dialog", { name: "Install open_code" })
    expect(kept).toBe(dialog)
    expect(within(kept).getByText("Installing: 40%")).toBeTruthy()

    await act(async () => {
      finishReload([GEMINI, GROK, OPENCODE, KIRO])
    })
    await waitFor(() => expect(row("open_code")).toBeTruthy())
    expect(screen.getByRole("dialog", { name: "Install open_code" })).toBe(
      dialog
    )
    expect(within(dialog).getByText("Installing: 40%")).toBeTruthy()
  })
})

describe("AcpAgentSettings — an agent's sections", () => {
  it("shows the registry's sections in order, with Advanced folded", async () => {
    const user = userEvent.setup()
    await renderPage()

    expect(sectionOrder()).toEqual([
      "overview",
      "accounts",
      "provider",
      "defaults",
      "instructions",
      "tools",
      "trust",
      "advanced",
    ])
    for (const title of [
      m.sections.overview,
      m.sections.provider,
      m.sections.defaults,
      m.sections.instructions,
      m.sections.tools,
      m.sections.trust,
    ]) {
      expect(
        screen.getByRole("heading", { level: 4, name: title })
      ).toBeTruthy()
    }
    // Accounts brings its own heading (C4's section), so the page adds none.
    expect(
      screen.queryByRole("heading", { level: 4, name: m.sections.accounts })
    ).toBeNull()

    expect(screen.queryByPlaceholderText(ENV_PLACEHOLDER)).toBeNull()
    await openAdvanced(user)
    expect(screen.getByPlaceholderText(ENV_PLACEHOLDER)).toHaveValue("KEEP=1")

    // Another agent, another set: Grok has no instructions file.
    await user.click(row("grok"))
    await waitFor(() => expect(shownAgent()).toBe("Grok"))
    expect(sectionOrder()).not.toContain("instructions")
    // Advanced stays as the user left it.
    expect(screen.getByPlaceholderText(ENV_PLACEHOLDER)).toBeTruthy()
  })

  it("drops the old wording", async () => {
    await renderPage()
    expect(
      screen.getByRole("heading", { level: 2, name: m.title })
    ).toBeTruthy()
    const text = document.body.textContent ?? ""
    expect(text).not.toContain("Agent SDK")
    expect(text).not.toContain("ACP adapter")
    expect(text).not.toContain("Distribution")
    expect(text).not.toContain("official installer")
  })

  it("renders the same sections under the phone's UI", async () => {
    vi.mocked(acpListAgents).mockResolvedValue([GEMINI, GROK])
    render(
      <MobileUiProvider>
        <AcpAgentSettings selectedAgentType="gemini" />
      </MobileUiProvider>,
      { wrapper: Providers }
    )
    expect(
      await screen.findByRole("heading", { level: 3, name: "Gemini CLI" })
    ).toBeTruthy()
    expect(sectionOrder()).toEqual([
      "overview",
      "accounts",
      "provider",
      "defaults",
      "instructions",
      "tools",
      "trust",
      "advanced",
    ])
    expect(
      screen.getAllByRole("button", { name: m.saveBar.save })
    ).toHaveLength(1)
  })
})

describe("AcpAgentSettings — one save bar", () => {
  it("has one Save for the page, and marks unsaved changes until discarded", async () => {
    const user = userEvent.setup()
    await renderPage()
    expect(
      screen.getAllByRole("button", { name: m.saveBar.save })
    ).toHaveLength(1)
    expect(screen.queryByText(m.saveBar.unsaved)).toBeNull()

    await openAdvanced(user)
    fireEvent.change(screen.getByPlaceholderText(ENV_PLACEHOLDER), {
      target: { value: "KEEP=2" },
    })
    expect(screen.getByText(m.saveBar.unsaved)).toBeTruthy()
    expect(
      within(row("gemini")).getByRole("img", {
        name: "Gemini CLI has unsaved changes",
      })
    ).toBeTruthy()

    await user.click(screen.getByRole("button", { name: m.saveBar.discard }))
    expect(screen.getByPlaceholderText(ENV_PLACEHOLDER)).toHaveValue("KEEP=1")
    expect(screen.queryByText(m.saveBar.unsaved)).toBeNull()
    expect(acpUpdateAgentEnv).not.toHaveBeenCalled()
  })

  it("stores the env and the instructions in one Save", async () => {
    const user = userEvent.setup()
    await renderPage()
    await openAdvanced(user)
    fireEvent.change(screen.getByPlaceholderText(ENV_PLACEHOLDER), {
      target: { value: "KEEP=2" },
    })
    fireEvent.change(screen.getByLabelText(m.systemInstructions.label), {
      target: { value: "# Edited" },
    })

    await user.click(screen.getByRole("button", { name: m.saveBar.save }))
    await waitFor(() =>
      expect(acpUpdateAgentConfig).toHaveBeenCalledWith("gemini", {
        system_instructions_content: "# Edited",
        system_instructions_file_path: "/home/u/.gemini/GEMINI.md",
      })
    )
    expect(acpUpdateAgentEnv).toHaveBeenCalledWith(
      "gemini",
      expect.objectContaining({ env: { KEEP: "2" } })
    )
    await waitFor(() =>
      expect(screen.queryByText(m.saveBar.unsaved)).toBeNull()
    )
  })

  it("doesn't turn off what an install turned on while the list was read", async () => {
    const missing = {
      instance: "gemini",
      launch: { type: "blocked", reason: "not_installed" },
      auth: "unknown",
      install: { type: "idle" },
      fix: "install",
    }
    readiness.snapshots = [missing]
    let finishList: (agents: AcpAgentInfo[]) => void = () => {}
    vi.mocked(acpListAgents).mockResolvedValue([GEMINI])
    vi.mocked(acpListAgents).mockReturnValueOnce(
      new Promise<AcpAgentInfo[]>((resolve) => {
        finishList = resolve
      })
    )
    render(<AcpAgentSettings />, { wrapper: Providers })
    await waitFor(() => expect(readiness.listeners).not.toEqual([]))
    pushReadiness(missing)
    pushReadiness({ ...missing, launch: { type: "ready" }, fix: undefined })
    // Asked before the install was through.
    await act(async () => finishList([{ ...GEMINI, enabled: false }]))
    await waitFor(() => expect(shownAgent()).toBe("Gemini CLI"))

    const user = userEvent.setup()
    await openAdvanced(user)
    fireEvent.change(screen.getByPlaceholderText(ENV_PLACEHOLDER), {
      target: { value: "KEEP=2" },
    })
    await user.click(screen.getByRole("button", { name: m.saveBar.save }))
    await waitFor(() =>
      expect(acpUpdateAgentEnv).toHaveBeenCalledWith(
        "gemini",
        expect.objectContaining({ enabled: true, env: { KEEP: "2" } })
      )
    )
  })

  it("asks before leaving an agent with unsaved changes", async () => {
    const user = userEvent.setup()
    await renderPage()
    await openAdvanced(user)
    const edit = () =>
      fireEvent.change(screen.getByPlaceholderText(ENV_PLACEHOLDER), {
        target: { value: "KEEP=2" },
      })
    edit()

    // Stay: nothing moves.
    await user.click(row("grok"))
    let prompt = await screen.findByRole("alertdialog")
    expect(
      within(prompt).getByText("Save your changes to Gemini CLI?")
    ).toBeTruthy()
    await user.click(
      within(prompt).getByRole("button", { name: m.saveBar.leaveCancel })
    )
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())
    expect(shownAgent()).toBe("Gemini CLI")
    expect(screen.getByPlaceholderText(ENV_PLACEHOLDER)).toHaveValue("KEEP=2")

    // Discard: the edit goes, the other agent opens.
    await user.click(row("grok"))
    prompt = await screen.findByRole("alertdialog")
    await user.click(
      within(prompt).getByRole("button", { name: m.saveBar.leaveDiscard })
    )
    await waitFor(() => expect(shownAgent()).toBe("Grok"))
    await user.click(row("gemini"))
    await waitFor(() => expect(shownAgent()).toBe("Gemini CLI"))
    expect(screen.getByPlaceholderText(ENV_PLACEHOLDER)).toHaveValue("KEEP=1")
    expect(acpUpdateAgentEnv).not.toHaveBeenCalled()

    // Save: stored first, then the other agent opens.
    edit()
    await user.click(row("grok"))
    prompt = await screen.findByRole("alertdialog")
    await user.click(
      within(prompt).getByRole("button", { name: m.saveBar.leaveSave })
    )
    await waitFor(() => expect(shownAgent()).toBe("Grok"))
    expect(acpUpdateAgentEnv).toHaveBeenCalledWith(
      "gemini",
      expect.objectContaining({ env: { KEEP: "2" } })
    )
  })

  it("asks before the window closes while anything is unsaved", async () => {
    const user = userEvent.setup()
    await renderPage()
    const close = () =>
      window.dispatchEvent(new Event("beforeunload", { cancelable: true }))
    expect(close()).toBe(true)

    await openAdvanced(user)
    fireEvent.change(screen.getByPlaceholderText(ENV_PLACEHOLDER), {
      target: { value: "KEEP=2" },
    })
    // `false`: the page held the close for the browser's prompt.
    expect(close()).toBe(false)

    await user.click(screen.getByRole("button", { name: m.saveBar.discard }))
    expect(close()).toBe(true)
  })

  it("lets the enable switch act alone, neither saving nor dropping an edit", async () => {
    const user = userEvent.setup()
    await renderPage()
    await openAdvanced(user)
    fireEvent.change(screen.getByPlaceholderText(ENV_PLACEHOLDER), {
      target: { value: "KEEP=2" },
    })

    await user.click(
      screen.getByRole("switch", { name: "Gemini CLI enable switch" })
    )
    await waitFor(() => expect(acpUpdateAgentEnv).toHaveBeenCalledTimes(1))
    const [, stored] = vi.mocked(acpUpdateAgentEnv).mock.calls[0]
    expect(stored.enabled).toBe(false)
    expect(stored.env).toEqual({ KEEP: "1" })
    // The edit is still there, still unsaved.
    expect(screen.getByPlaceholderText(ENV_PLACEHOLDER)).toHaveValue("KEEP=2")
    expect(screen.getByText(m.saveBar.unsaved)).toBeTruthy()
  })
})
