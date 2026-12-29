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
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import type {
  AgentInstanceId,
  ReadinessFix,
  ReadinessSnapshot,
} from "@/lib/agent-contract"
import type { InstallPlan } from "@/lib/api/agent-readiness"
import {
  needsSignIn,
  notInstalled,
  ready,
} from "@/components/agents/readiness-row/test-fixtures"

type List = () => Promise<ReadinessSnapshot[]>
type Refresh = (instance?: AgentInstanceId) => Promise<ReadinessSnapshot[]>
type ApplyFix = (
  instance: AgentInstanceId,
  fix: ReadinessFix
) => Promise<ReadinessSnapshot>
type Cancel = (instance: AgentInstanceId) => Promise<ReadinessSnapshot>
type Subscribe = (cb: (snapshot: ReadinessSnapshot) => void) => () => void
type GetPlan = (instance: AgentInstanceId) => Promise<InstallPlan>
type ChooseBinary = (
  instance: AgentInstanceId,
  path: string
) => Promise<ReadinessSnapshot>

const api = vi.hoisted(() => ({
  shouldOfferAgentGuide: vi.fn<() => Promise<boolean>>(),
  listAgentReadiness: vi.fn<List>(),
  refreshAgentReadiness: vi.fn<Refresh>(),
  applyReadinessFix: vi.fn<ApplyFix>(),
  cancelAgentInstall: vi.fn<Cancel>(),
  subscribeAgentReadiness: vi.fn<Subscribe>(),
  getAgentInstallPlan: vi.fn<GetPlan>(),
  chooseAgentBinary: vi.fn<ChooseBinary>(),
  openSettingsWindow: vi.fn(async () => {}),
}))

vi.mock("@/lib/api/onboarding", () => ({
  shouldOfferAgentGuide: api.shouldOfferAgentGuide,
}))
vi.mock("@/lib/api/agent-readiness", () => ({
  listAgentReadiness: api.listAgentReadiness,
  refreshAgentReadiness: api.refreshAgentReadiness,
  applyReadinessFix: api.applyReadinessFix,
  cancelAgentInstall: api.cancelAgentInstall,
  subscribeAgentReadiness: api.subscribeAgentReadiness,
  getAgentInstallPlan: api.getAgentInstallPlan,
  chooseAgentBinary: api.chooseAgentBinary,
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  onTransportReconnect: () => null,
}))
vi.mock("@/lib/api", () => ({
  openSettingsWindow: api.openSettingsWindow,
}))
vi.mock("@/stores/sources-store", () => ({
  useSources: () => ({ kinds: null, current: null }),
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

import { AgentGuide } from "./agent-guide"

let emit: (snapshot: ReadinessSnapshot) => void = () => {}

function renderGuide() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
      <AgentGuide />
    </NextIntlClientProvider>
  )
}

const NONE_READY = [
  needsSignIn("claude_code"),
  notInstalled("codex"),
  notInstalled("pi"),
  notInstalled("open_code"),
  notInstalled("gemini"),
  notInstalled("kiro"),
]

const CODEX_PLAN: InstallPlan = {
  instance: "codex",
  route: "managed_download",
  version: "0.170.0",
  source: "https://releases.example.test/codex/channels/latest",
  directory: "/data/agent-runtimes/codex/0.170.0",
  prerequisites: [],
}

beforeEach(() => {
  vi.clearAllMocks()
  api.shouldOfferAgentGuide.mockResolvedValue(true)
  api.listAgentReadiness.mockResolvedValue(NONE_READY)
  api.refreshAgentReadiness.mockResolvedValue(NONE_READY)
  api.getAgentInstallPlan.mockResolvedValue(CODEX_PLAN)
  api.subscribeAgentReadiness.mockImplementation((cb) => {
    emit = cb
    return () => {}
  })
})
afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

describe("AgentGuide visibility", () => {
  it("stays hidden when the backend doesn't offer it", async () => {
    api.shouldOfferAgentGuide.mockResolvedValue(false)
    const { container } = renderGuide()
    await waitFor(() => expect(api.shouldOfferAgentGuide).toHaveBeenCalled())
    expect(container).toBeEmptyDOMElement()
    expect(api.listAgentReadiness).not.toHaveBeenCalled()
  })

  it("stays hidden when the check fails", async () => {
    api.shouldOfferAgentGuide.mockRejectedValue(new Error("offline"))
    vi.spyOn(console, "error").mockImplementation(() => {})
    const { container } = renderGuide()
    await waitFor(() => expect(api.shouldOfferAgentGuide).toHaveBeenCalled())
    expect(container).toBeEmptyDOMElement()
  })

  it("shows the featured rows when no agent is ready", async () => {
    renderGuide()
    const guide = await screen.findByRole("region", {
      name: "Set up an agent to start",
    })
    const list = await within(guide).findByRole("list", { name: "Agents" })
    const rows = within(list).getAllByRole("listitem")
    // Featured agents only: kiro wasn't found, so it isn't offered here.
    expect(rows).toHaveLength(5)
    expect(rows[0]).toHaveTextContent("Claude Code")
    expect(rows[0]).toHaveTextContent("Needs sign-in")
    expect(rows[1]).toHaveTextContent("Codex")
    expect(rows[2]).toHaveTextContent("Pi")
  })

  it("stays hidden when an agent is already ready", async () => {
    api.listAgentReadiness.mockResolvedValue([
      ready("codex"),
      ...NONE_READY.slice(2),
    ])
    renderGuide()
    await waitFor(() => expect(api.listAgentReadiness).toHaveBeenCalled())
    await waitFor(() => expect(screen.queryByRole("region")).toBeNull())
  })

  it("goes away once an agent turns ready", async () => {
    renderGuide()
    await screen.findAllByRole("listitem")
    act(() => emit(ready("claude_code")))
    await waitFor(() => expect(screen.queryByRole("region")).toBeNull())
  })
})

describe("AgentGuide's list", () => {
  it("doesn't undo what changed while it was on its way", async () => {
    let answer: (list: ReadinessSnapshot[]) => void = () => {}
    api.listAgentReadiness.mockReturnValue(
      new Promise<ReadinessSnapshot[]>((resolve) => {
        answer = resolve
      })
    )
    renderGuide()
    await waitFor(() => expect(api.listAgentReadiness).toHaveBeenCalled())
    act(() => emit(ready("claude_code")))
    // Read before Claude Code turned ready.
    await act(async () => answer(NONE_READY))
    expect(screen.queryByRole("region")).toBeNull()
  })
})

describe("AgentGuide actions", () => {
  it("re-detects every agent", async () => {
    renderGuide()
    await userEvent.click(
      await screen.findByRole("button", { name: "Re-detect" })
    )
    await waitFor(() =>
      expect(api.refreshAgentReadiness).toHaveBeenCalledWith()
    )
  })

  it("opens the agents settings to add an agent", async () => {
    renderGuide()
    await userEvent.click(
      await screen.findByRole("button", { name: "Add an agent…" })
    )
    expect(api.openSettingsWindow).toHaveBeenCalledWith("agents")
  })

  it("signs in through the unified dialog, then re-detects that agent", async () => {
    renderGuide()
    await userEvent.click(
      await screen.findByRole("button", { name: "Sign in" })
    )
    const dialog = await screen.findByRole("dialog", {
      name: "Sign in to claude_code",
    })
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Close sign-in" })
    )
    await waitFor(() =>
      expect(api.refreshAgentReadiness).toHaveBeenCalledWith("claude_code")
    )
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("explains an install in its dialog before installing", async () => {
    api.applyReadinessFix.mockResolvedValue({
      ...notInstalled("codex"),
      install: { type: "installing", progress: 5 },
    })
    renderGuide()
    const installs = await screen.findAllByRole("button", { name: "Install" })
    await userEvent.click(installs[0])

    const dialog = await screen.findByRole("dialog", { name: "Install Codex" })
    expect(await within(dialog).findByText("0.170.0")).toBeInTheDocument()
    expect(api.getAgentInstallPlan).toHaveBeenCalledWith("codex")
    expect(api.applyReadinessFix).not.toHaveBeenCalled()

    await userEvent.click(
      within(dialog).getByRole("button", { name: "Install" })
    )
    expect(api.applyReadinessFix).toHaveBeenCalledWith("codex", "install")
    // The row shows the progress too, and keeps it once the dialog closes.
    const row = document.getElementById("readiness-row-codex")
    await waitFor(() => expect(row).toHaveTextContent("Installing… 5%"))
  })

  it("cancels an install another window started", async () => {
    const running: ReadinessSnapshot = {
      ...notInstalled("codex"),
      install: { type: "installing", progress: 5, cancellable: true },
    }
    api.cancelAgentInstall.mockResolvedValue(running)
    renderGuide()
    await screen.findAllByRole("button", { name: "Install" })
    act(() => emit(running))
    await userEvent.click(
      await screen.findByRole("button", { name: "Cancel install" })
    )
    expect(api.cancelAgentInstall).toHaveBeenCalledWith("codex")

    act(() => emit(notInstalled("codex")))
    const row = document.getElementById("readiness-row-codex")
    expect(row).toHaveTextContent("Not installed")
    expect(within(row!).queryByRole("alert")).toBeNull()
  })

  it("chooses an installed binary in its dialog", async () => {
    api.listAgentReadiness.mockResolvedValue([
      NONE_READY[0],
      { ...notInstalled("codex"), install: { type: "failed", log: "boom" } },
      ...NONE_READY.slice(2),
    ])
    api.chooseAgentBinary.mockResolvedValue(ready("codex"))
    renderGuide()
    await userEvent.click(
      await screen.findByRole("button", { name: "Choose an installed binary…" })
    )

    const dialog = await screen.findByRole("dialog", {
      name: "Choose an installed binary",
    })
    expect(api.openSettingsWindow).not.toHaveBeenCalled()
    await userEvent.type(
      within(dialog).getByLabelText("Path to the Codex binary"),
      "/opt/codex/bin/codex"
    )
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Use this binary" })
    )
    expect(api.chooseAgentBinary).toHaveBeenCalledWith(
      "codex",
      "/opt/codex/bin/codex"
    )
    // Codex is ready now, so the guide steps aside; the dialog stays to say so.
    expect(
      await within(dialog).findByText(
        "Codeg will use Codex 1.0.0 from this path."
      )
    ).toBeInTheDocument()
    expect(screen.queryByRole("region", { hidden: true })).toBeNull()
    expect(dialog).toBeInTheDocument()
  })

  it("retries a failed install through the install dialog", async () => {
    api.listAgentReadiness.mockResolvedValue([
      NONE_READY[0],
      { ...notInstalled("codex"), install: { type: "failed", log: "boom" } },
      ...NONE_READY.slice(2),
    ])
    renderGuide()
    await userEvent.click(await screen.findByRole("button", { name: "Retry" }))
    expect(
      await screen.findByRole("dialog", { name: "Install Codex" })
    ).toBeInTheDocument()
    expect(api.applyReadinessFix).not.toHaveBeenCalled()
  })

  it("applies the other fixes directly", async () => {
    api.listAgentReadiness.mockResolvedValue([
      ...NONE_READY.slice(0, 3),
      {
        instance: "open_code",
        launch: { type: "blocked", reason: "disabled" },
        auth: "unknown",
        install: { type: "idle" },
        fix: "enable",
      },
      ...NONE_READY.slice(4),
    ])
    api.applyReadinessFix.mockResolvedValue(ready("open_code"))
    renderGuide()
    await userEvent.click(
      await screen.findByRole("button", { name: "Turn on" })
    )
    await waitFor(() =>
      expect(api.applyReadinessFix).toHaveBeenCalledWith("open_code", "enable")
    )
    expect(screen.queryByRole("dialog")).toBeNull()
  })
})

// The guide sits in the new-conversation area, which the phone UI's
// conversation view shows too.
describe("AgentGuide on the phone UI", () => {
  it("renders its rows and actions", async () => {
    render(
      <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
        <MobileUiProvider>
          <AgentGuide />
        </MobileUiProvider>
      </NextIntlClientProvider>
    )
    const guide = await screen.findByRole("region", {
      name: "Set up an agent to start",
    })
    const list = await within(guide).findByRole("list", { name: "Agents" })
    expect(within(list).getAllByRole("listitem")).toHaveLength(5)
    expect(
      within(guide).getByRole("button", { name: "Re-detect" })
    ).toBeInTheDocument()
    expect(
      within(guide).getByRole("button", { name: "Add an agent…" })
    ).toBeInTheDocument()
  })
})
