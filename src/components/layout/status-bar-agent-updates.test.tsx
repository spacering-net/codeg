import { act, fireEvent, render, screen, within } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { toast } from "sonner"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { ready } from "@/components/agents/readiness-row/test-fixtures"
import type { UpdateContextValue } from "@/components/providers/update-provider"
import { agentInfo } from "@/components/settings/agents/page/test-fixtures"
import enMessages from "@/i18n/messages/en.json"
import type { ReadinessSnapshot } from "@/lib/agent-contract"
import type { AcpAgentInfo, AgentType } from "@/lib/types"

const api = vi.hoisted(() => ({
  listed: [] as AcpAgentInfo[],
  /** What is really installed, where it isn't what the list says. */
  installed: {} as Record<string, string | null>,
  agentsUpdated: () => {},
  detect: vi.fn(),
  snapshots: [] as ReadinessSnapshot[],
  push: (() => {}) as (snapshot: ReadinessSnapshot) => void,
  upgrade: vi.fn(),
}))
vi.mock("@/lib/api", () => ({
  acpListAgents: vi.fn(async () => api.listed),
  acpDetectAgentLocalVersion: api.detect,
}))
vi.mock("@/lib/api/agent-readiness", () => ({
  listAgentReadiness: vi.fn(async () => api.snapshots),
  refreshAgentReadiness: vi.fn(async () => []),
  subscribeAgentReadiness: (listener: typeof api.push) => {
    api.push = listener
    return () => {}
  },
  upgradeAgents: api.upgrade,
}))
vi.mock("@/lib/platform", async (orig) => ({
  ...(await orig<typeof import("@/lib/platform")>()),
  subscribe: vi.fn(async (_event: string, handler: () => void) => {
    api.agentsUpdated = handler
    return () => {}
  }),
  onTransportReconnect: () => null,
}))
vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn(), info: vi.fn(), warning: vi.fn() },
}))

let app: UpdateContextValue | null = null
vi.mock("@/components/providers/update-provider", () => ({
  useAppUpdate: () => app,
}))

import { resetAcpAgentsStore } from "@/hooks/use-acp-agents"
import { resetAgentAvailability } from "@/hooks/use-agent-availability"

import { StatusBarAgentUpdates } from "./status-bar-agent-updates"
import { resetAgentUpdates } from "./use-agent-updates"

const behind = { registry_version: "2.0.0", installed_version: "1.0.0" }
const GEMINI = agentInfo({
  agent_type: "gemini",
  name: "Gemini CLI",
  sort_order: 1,
  ...behind,
})
const GROK = agentInfo({
  agent_type: "grok",
  name: "Grok",
  sort_order: 2,
  ...behind,
})

const ANNOUNCED = "codeg.updateCheck.announcedAgents"
const PUT_OFF = "codeg.updateCheck.putOffAgents"
const stored = (key: string): unknown =>
  JSON.parse(localStorage.getItem(key) ?? "null")

/** The app as its provider tells of it. */
function appWith(more: Partial<UpdateContextValue> = {}): UpdateContextValue {
  return {
    state: { seq: 1, status: "idle" },
    isBusy: false,
    checking: false,
    available: null,
    dismissedVersion: null,
    ...more,
  } as UpdateContextValue
}
const RELEASE = { version: "0.61.0", body: "", date: "2026-12-29" }

const page = () => (
  <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
    <input aria-label="composer" />
    <StatusBarAgentUpdates />
  </NextIntlClientProvider>
)

/** Lets what is on its way arrive, timers that are due included. */
async function settle(ms = 0) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
  })
  for (let turn = 0; turn < 3; turn += 1) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
  }
}

/** The window, once its agents were looked at. */
async function show(...agents: AcpAgentInfo[]) {
  api.listed = agents
  const view = render(page())
  await settle(10_000)
  return {
    ...view,
    /** The app's own update stands otherwise now. */
    tellApp: async (more: Partial<UpdateContextValue>) => {
      app = appWith(more)
      view.rerender(page())
      await settle()
    },
  }
}

/** What a reload leaves: the browser's storage. */
function forgetWindow() {
  resetAcpAgentsStore()
  resetAgentAvailability()
  resetAgentUpdates()
}

const tell = async (...snapshots: ReadinessSnapshot[]) => {
  act(() => snapshots.forEach((snapshot) => api.push(snapshot)))
  await settle()
}
const of = (
  agentType: AgentType,
  install: ReadinessSnapshot["install"]
): ReadinessSnapshot => ({ ...ready(agentType), install })
const upgrading = { type: "installing", upgrading: true } as const

const isOpen = () => screen.queryByText("New agent versions") !== null
const button = (name: string | RegExp) => screen.getByRole("button", { name })
const pill = () => button(/agents? (to upgrade|upgraded)$|^Upgrading…$/)
const press = async (one: HTMLElement) => {
  fireEvent.click(one)
  await settle()
}
const rowOf = (name: string) =>
  within(button(`Upgrade: ${name}`).closest("li") as HTMLElement)
const isLoading = (one: HTMLElement) =>
  one.getAttribute("aria-busy") === "true" &&
  one.querySelector(".animate-spin") !== null

beforeEach(() => {
  vi.useFakeTimers()
  localStorage.clear()
  forgetWindow()
  app = appWith()
  api.snapshots = []
  api.installed = {}
  api.detect.mockReset().mockImplementation(async (agentType: AgentType) => {
    if (agentType in api.installed) return api.installed[agentType]
    const agent = api.listed.find((one) => one.agent_type === agentType)
    return agent?.installed_version ?? null
  })
  api.upgrade.mockReset().mockResolvedValue(undefined)
  for (const say of [toast.success, toast.error]) vi.mocked(say).mockClear()
})

afterEach(() => {
  vi.useRealTimers()
})

describe("which agents are offered", () => {
  it("renders nothing when there is nothing newer", async () => {
    await show({ ...GEMINI, installed_version: "2.0.0" })
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("lists only what the settings can upgrade", async () => {
    api.snapshots = [
      {
        ...ready("claude_code"),
        source: { origin: "mine", path: "/usr/local/bin/claude" },
        advisories: [{ type: "update_available", version: "3.0.0" }],
      },
    ]
    await show(
      agentInfo({
        agent_type: "claude_code",
        name: "Claude Code",
        distribution_type: "native",
        ...behind,
      }),
      GEMINI,
      { ...GROK, enabled: false }
    )
    expect(pill()).toHaveTextContent("1 agent to upgrade")
    expect(screen.getAllByRole("listitem")).toHaveLength(1)
    expect(rowOf("Gemini CLI").getByText("1.0.0 → 2.0.0")).toBeVisible()
    // The one row has the button for it.
    expect(screen.queryByRole("button", { name: "Upgrade all" })).toBeNull()
  })

  it("goes by what is installed now, not by what Codeg put there", async () => {
    api.installed = { gemini: "2.0.0", grok: "1.5.0" }
    await show(GEMINI, GROK)
    expect(pill()).toHaveTextContent("1 agent to upgrade")
    expect(rowOf("Grok").getByText("1.5.0 → 2.0.0")).toBeVisible()
    expect(api.detect).toHaveBeenCalledTimes(2)
  })

  it("offers one whose install is older than what Codeg put there", async () => {
    api.installed = { gemini: "1.0.0" }
    await show({ ...GEMINI, installed_version: "2.0.0" })
    expect(isOpen()).toBe(true)
    expect(rowOf("Gemini CLI").getByText("1.0.0 → 2.0.0")).toBeVisible()
  })

  it("goes by the list where the version can't be read", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {})
    api.detect.mockRejectedValue(new Error("no npm"))
    await show(GEMINI)
    expect(rowOf("Gemini CLI").getByText("1.0.0 → 2.0.0")).toBeVisible()
    warn.mockRestore()
  })
})

describe("opening by itself", () => {
  it("opens once the agents were looked at, and leaves the focus", async () => {
    api.listed = [GEMINI]
    render(page())
    const composer = screen.getByRole("textbox", { name: "composer" })
    composer.focus()
    await settle(9_000)
    expect(screen.queryByRole("button")).toBeNull()

    await settle(1_000)
    expect(isOpen()).toBe(true)
    expect(composer).toHaveFocus()
    expect(stored(ANNOUNCED)).toEqual({ gemini: "2.0.0" })
  })

  it("doesn't open again for the same version, however it is shown anew", async () => {
    const { unmount } = await show(GEMINI)
    expect(isOpen()).toBe(true)

    // The status bar mounts anew.
    unmount()
    const again = await show(GEMINI)
    expect(pill()).toHaveTextContent("1 agent to upgrade")
    expect(isOpen()).toBe(false)

    // A reload, or a second window.
    again.unmount()
    forgetWindow()
    const reloaded = await show(GEMINI)
    expect(pill()).toHaveTextContent("1 agent to upgrade")
    expect(isOpen()).toBe(false)

    // There is a version it hasn't shown.
    reloaded.unmount()
    forgetWindow()
    await show(GEMINI, { ...GROK, registry_version: "3.0.0" })
    expect(isOpen()).toBe(true)
  })

  it("only lights the pill for a version that turns up later", async () => {
    await show({ ...GEMINI, installed_version: "2.0.0" })
    api.listed = [GEMINI]
    act(() => api.agentsUpdated())
    await settle()
    expect(pill()).toHaveTextContent("1 agent to upgrade")
    expect(isOpen()).toBe(false)
  })

  it("waits while the app has an update of its own to speak of", async () => {
    app = appWith({ checking: true })
    const { tellApp } = await show(GEMINI)
    expect(pill()).toBeVisible()
    expect(isOpen()).toBe(false)

    await tellApp({ available: RELEASE })
    expect(isOpen()).toBe(false)
    expect(stored(ANNOUNCED)).toBeNull()

    await tellApp({ available: RELEASE, dismissedVersion: RELEASE.version })
    expect(isOpen()).toBe(true)
  })

  it("gives way to the app's update, and opens again once that is put off", async () => {
    const shown = show(GEMINI)
    // Before it opens: going there afterwards closes it.
    const composer = screen.getByRole("textbox", { name: "composer" })
    composer.focus()
    const { tellApp } = await shown
    expect(isOpen()).toBe(true)

    await tellApp({ available: RELEASE })
    expect(isOpen()).toBe(false)
    expect(composer).toHaveFocus()
    expect(stored(ANNOUNCED)).toEqual({})

    await tellApp({ available: RELEASE, dismissedVersion: RELEASE.version })
    expect(isOpen()).toBe(true)
    expect(stored(ANNOUNCED)).toEqual({ gemini: "2.0.0" })
  })

  it("doesn't open again when the user has seen it by then", async () => {
    app = appWith({ available: RELEASE })
    const { tellApp } = await show(GEMINI)
    await press(pill())
    expect(isOpen()).toBe(true)
    await press(pill())

    await tellApp({ available: RELEASE, dismissedVersion: RELEASE.version })
    expect(isOpen()).toBe(false)
  })
})

describe("Later", () => {
  it("leaves a quiet icon, until there is a version that wasn't put off", async () => {
    await show(GEMINI)
    await press(button("Later"))
    expect(isOpen()).toBe(false)
    expect(stored(PUT_OFF)).toEqual({ gemini: "2.0.0" })
    expect(pill()).toHaveAccessibleName("1 agent to upgrade")
    expect(pill().textContent).toBe("")
    expect(pill().className).not.toContain("text-primary")

    // Still there to be upgraded, without asking again to put it off.
    await press(pill())
    expect(button("Upgrade: Gemini CLI")).toBeEnabled()
    expect(screen.queryByRole("button", { name: "Later" })).toBeNull()
    await press(button("Close"))
    expect(isOpen()).toBe(false)

    api.listed = [{ ...GEMINI, registry_version: "3.0.0" }]
    act(() => api.agentsUpdated())
    await settle()
    expect(pill()).toHaveTextContent("1 agent to upgrade")
    expect(pill().className).toContain("text-primary")
  })

  it("is heard from another window", async () => {
    await show(GEMINI)
    await press(pill())
    expect(pill()).toHaveTextContent("1 agent to upgrade")
    localStorage.setItem(PUT_OFF, JSON.stringify({ gemini: "2.0.0" }))
    act(() => {
      window.dispatchEvent(new StorageEvent("storage", { key: PUT_OFF }))
    })
    expect(pill().textContent).toBe("")
  })
})

describe("upgrading", () => {
  it("upgrades one: only its button loads, and it stays until the popover closes", async () => {
    let answer = () => {}
    api.upgrade.mockReturnValue(
      new Promise<void>((resolve) => {
        answer = resolve
      })
    )
    await show(GEMINI, GROK)
    await press(button("Upgrade: Gemini CLI"))
    expect(api.upgrade).toHaveBeenCalledTimes(1)
    expect(api.upgrade).toHaveBeenCalledWith(["gemini"])
    expect(isLoading(button("Upgrade: Gemini CLI"))).toBe(true)
    for (const other of ["Upgrade: Grok", "Upgrade all"]) {
      expect(isLoading(button(other))).toBe(false)
      expect(button(other)).toBeEnabled()
    }

    answer()
    await tell(of("gemini", { type: "queued" }))
    expect(rowOf("Gemini CLI").getByText("Waiting to upgrade")).toBeVisible()
    await tell(of("gemini", upgrading))
    expect(rowOf("Gemini CLI").getByText("Upgrading to 2.0.0…")).toBeVisible()
    expect(pill()).toHaveTextContent("Upgrading…")
    expect(pill()).toHaveAttribute("title", "1 agent left to upgrade")
    expect(isLoading(button("Upgrade all"))).toBe(false)

    await tell(of("gemini", { type: "idle" }))
    expect(rowOf("Gemini CLI").getByText("2.0.0")).toBeInTheDocument()
    expect(button("Upgrade: Gemini CLI")).toHaveClass("invisible")
    expect(screen.getAllByRole("listitem")).toHaveLength(2)
    expect(toast.success).toHaveBeenCalledTimes(1)

    await press(pill())
    await press(pill())
    expect(screen.getAllByRole("listitem")).toHaveLength(1)
    expect(button("Upgrade: Grok")).toBeEnabled()
  })

  it("upgrades all that are offered, and is gone once nothing is left", async () => {
    await show(GEMINI, GROK)
    await press(button("Upgrade all"))
    expect(api.upgrade).toHaveBeenCalledTimes(1)
    expect(api.upgrade).toHaveBeenCalledWith(["gemini", "grok"])

    await tell(of("gemini", upgrading), of("grok", { type: "queued" }))
    expect(isLoading(button("Upgrade all"))).toBe(true)
    expect(button("Upgrade all")).toBeDisabled()

    // It goes on without the popover.
    await press(button("Close"))
    expect(isOpen()).toBe(false)
    expect(pill()).toHaveTextContent("Upgrading…")
    await tell(of("gemini", { type: "idle" }), of("grok", upgrading))
    await press(pill())
    expect(screen.getAllByRole("listitem")).toHaveLength(1)

    await tell(of("grok", { type: "idle" }))
    expect(isOpen()).toBe(true)
    expect(pill().textContent).toBe("")
    expect(toast.success).toHaveBeenCalledTimes(1)
    expect(toast.success).toHaveBeenCalledWith("2 agents upgraded", undefined)

    await press(button("Close"))
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("offers one that failed again, and says why", async () => {
    await show(GEMINI)
    await press(button("Upgrade: Gemini CLI"))
    await tell(of("gemini", upgrading))
    await tell(of("gemini", { type: "failed", log: "no space left" }))
    expect(toast.error).toHaveBeenCalledTimes(1)
    expect(toast.error).toHaveBeenCalledWith("Gemini CLI Upgrade failed", {
      description: "no space left",
    })
    expect(button("Upgrade: Gemini CLI")).toBeEnabled()
    expect(rowOf("Gemini CLI").getByText("1.0.0 → 2.0.0")).toBeVisible()
  })

  it("shows what another window asked for, and leaves it to that to say how it ended", async () => {
    await show(GEMINI, GROK)
    await tell(of("gemini", upgrading), of("grok", { type: "queued" }))
    expect(pill()).toHaveAttribute("title", "2 agents left to upgrade")
    await tell(
      of("gemini", { type: "failed", log: "no space left" }),
      of("grok", upgrading)
    )
    await tell(of("grok", { type: "idle" }))
    expect(pill()).toHaveTextContent("1 agent to upgrade")
    expect(toast.error).not.toHaveBeenCalled()
    expect(toast.success).not.toHaveBeenCalled()
  })
})
