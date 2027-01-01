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
import { beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/api", () => ({
  getDelegationSettings: vi.fn(),
  setDelegationSettings: vi.fn(),
  acpListAgents: vi.fn(),
  // The assistants tab's store.
  assistantList: vi.fn(async () => []),
  assistantCreate: vi.fn(),
  assistantUpdate: vi.fn(),
  assistantDelete: vi.fn(),
  assistantReorder: vi.fn(),
  describeAgentOptions: vi.fn(() => new Promise(() => {})),
}))
const registry = vi.hoisted(() => ({ agents: [] as unknown[] }))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({
    agents: registry.agents,
    fresh: true,
    refresh: () => {},
  }),
}))
vi.mock("@/lib/api/sources", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/sources")>()),
  listSources: vi.fn(),
}))

vi.mock("sonner", () => ({
  toast: {
    success: vi.fn(),
    error: vi.fn(),
  },
}))

// Capture the settings-change handler so a test can play a remote write back.
let delegationHandler: ((p: unknown) => void) | undefined
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn((event: string, handler: (p: unknown) => void) => {
    if (event === "delegation-settings://changed") delegationHandler = handler
    return Promise.resolve(() => {})
  }),
  onTransportReconnect: vi.fn(() => () => {}),
}))

import {
  testSource,
  testSources,
} from "@/components/agents/source-picker/test-fixtures"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import { DelegationSettingsSection } from "./delegation-settings"
import enMessages from "@/i18n/messages/en.json"
import {
  acpListAgents,
  getDelegationSettings,
  setDelegationSettings,
  type DelegationSettings,
} from "@/lib/api"
import { listSources } from "@/lib/api/sources"
import type { AcpAgentInfo } from "@/lib/types"
import { resetSourcesForTest } from "@/stores/sources-store"

const mockGetDelegationSettings = vi.mocked(getDelegationSettings)
const mockSetDelegationSettings = vi.mocked(setDelegationSettings)
const mockAcpListAgents = vi.mocked(acpListAgents)

/** Just the fields the panel reads off an agent. */
function agent(
  name: string,
  enabled: boolean,
  hostToolsAgentMode: boolean
): AcpAgentInfo {
  return {
    name,
    enabled,
    host_tools_agent_mode: hostToolsAgentMode,
  } as unknown as AcpAgentInfo
}

function renderWithIntl() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <DelegationSettingsSection />
    </NextIntlClientProvider>
  )
}

/**
 * Waits for the first load to land. Every control is on screen from the first
 * render, showing the defaults and locked, so finding one says nothing about
 * the load, and a click on a locked one is dropped. Only the load locks the
 * switch. The agent list, answered at once here too, lands in the same render.
 */
function loaded() {
  return waitFor(() =>
    expect(screen.getByLabelText("Enable delegation")).toBeEnabled()
  )
}

function settings(
  overrides: Partial<DelegationSettings> = {}
): DelegationSettings {
  // Mirror the new backend default (DelegationSettings::default) so tests
  // that don't care about the toggle reflect the production wire shape.
  // Tests that need delegation active for save/depth assertions must
  // override explicitly.
  return {
    enabled: false,
    depth_limit: 1,
    parallel_limit: 8,
    agent_defaults: {},
    ...overrides,
  }
}

beforeEach(() => {
  delegationHandler = undefined
  registry.agents = []
  resetSourcesForTest()
  vi.mocked(listSources).mockReset().mockResolvedValue([])
  mockGetDelegationSettings.mockReset()
  mockSetDelegationSettings.mockReset()
  mockAcpListAgents.mockReset()
  mockAcpListAgents.mockResolvedValue([])
})

describe("DelegationSettingsSection", () => {
  /** The status-bar codeg-mcp popover flips `enabled` on its own, and Save here
   * submits the whole record. A form left open across such a toggle must adopt
   * it, or changing only the depth limit would switch delegation back off. */
  it("adopts a remote enable instead of reverting it on save", async () => {
    mockGetDelegationSettings.mockResolvedValue(settings({ enabled: false }))
    mockSetDelegationSettings.mockImplementation(async (v) => v)
    renderWithIntl()
    await loaded()
    const toggle = screen.getByLabelText("Enable delegation")
    expect(toggle).toHaveAttribute("data-state", "unchecked")

    act(() => delegationHandler?.(settings({ enabled: true, depth_limit: 1 })))
    await waitFor(() => expect(toggle).toHaveAttribute("data-state", "checked"))

    fireEvent.click(screen.getByRole("button", { name: "Save" }))
    await waitFor(() =>
      expect(mockSetDelegationSettings).toHaveBeenCalledWith(
        expect.objectContaining({ enabled: true })
      )
    )
  })

  /** ...but a switch the user already moved keeps their pending value. */
  it("keeps a pending local edit when a remote write lands", async () => {
    mockGetDelegationSettings.mockResolvedValue(settings({ enabled: false }))
    mockSetDelegationSettings.mockImplementation(async (v) => v)
    renderWithIntl()
    await loaded()
    const toggle = screen.getByLabelText("Enable delegation")

    fireEvent.click(toggle)
    await waitFor(() => expect(toggle).toHaveAttribute("data-state", "checked"))

    act(() => delegationHandler?.(settings({ enabled: false })))
    await waitFor(() => expect(toggle).toHaveAttribute("data-state", "checked"))
  })

  it("renders the enable switch and depth input", async () => {
    mockGetDelegationSettings.mockResolvedValue(settings())

    renderWithIntl()

    expect(
      await screen.findByLabelText("Maximum delegation depth")
    ).toBeInTheDocument()
    expect(screen.getByLabelText("Enable delegation")).toBeInTheDocument()
    expect(
      screen.getByLabelText("Sub-agents running at once")
    ).toBeInTheDocument()
    // No timeout knob anymore — cancel flows through MCP notifications.
    expect(screen.queryByLabelText(/timeout/i)).not.toBeInTheDocument()
  })

  it("names the agents whose sandbox switch withholds the delegation tools", async () => {
    // The reported confusion: the master switch reads "on" and the tools are
    // still missing, because a per-agent switch withholds them.
    mockGetDelegationSettings.mockResolvedValue(settings({ enabled: true }))
    mockAcpListAgents.mockResolvedValue([
      agent("Codex", true, true),
      agent("Claude Code", true, true),
      // Not affected: knob off, or the agent is disabled entirely.
      agent("Grok", true, false),
      agent("Pi", false, true),
    ])

    renderWithIntl()

    const note = await screen.findByText(/won't get delegation tools/)
    expect(note).toHaveTextContent("Codex, Claude Code")
    expect(note).not.toHaveTextContent("Grok")
    expect(note).not.toHaveTextContent("Pi")
  })

  it("says nothing when no agent hands its channels back", async () => {
    mockGetDelegationSettings.mockResolvedValue(settings({ enabled: true }))
    mockAcpListAgents.mockResolvedValue([agent("Grok", true, false)])

    renderWithIntl()

    await loaded()
    expect(
      screen.queryByText(/won't get delegation tools/)
    ).not.toBeInTheDocument()
  })

  it("says nothing while delegation itself is off", async () => {
    // The switch above already explains the absence; a second reason would
    // just be noise.
    mockGetDelegationSettings.mockResolvedValue(settings({ enabled: false }))
    mockAcpListAgents.mockResolvedValue([agent("Codex", true, true)])

    renderWithIntl()

    await loaded()
    expect(
      screen.queryByText(/won't get delegation tools/)
    ).not.toBeInTheDocument()
  })

  it("saves how many agents of a conversation may run at once, within the range", async () => {
    mockGetDelegationSettings.mockResolvedValue(
      settings({ enabled: true, parallel_limit: 3 })
    )
    mockSetDelegationSettings.mockImplementation(async (next) => next)

    renderWithIntl()
    await loaded()

    const input = screen.getByLabelText("Sub-agents running at once")
    expect(input).toHaveValue(3)
    fireEvent.change(input, { target: { value: "200" } })
    fireEvent.click(screen.getByRole("button", { name: "Save" }))

    await waitFor(() => {
      expect(mockSetDelegationSettings).toHaveBeenCalledWith({
        enabled: true,
        depth_limit: 1,
        parallel_limit: 64,
        agent_defaults: {},
      })
    })
  })

  it("saves a cleared limit as the default, not as the lowest", async () => {
    mockGetDelegationSettings.mockResolvedValue(
      settings({ enabled: true, parallel_limit: 3 })
    )
    mockSetDelegationSettings.mockImplementation(async (next) => next)

    renderWithIntl()
    await loaded()

    fireEvent.change(screen.getByLabelText("Sub-agents running at once"), {
      target: { value: "" },
    })
    fireEvent.click(screen.getByRole("button", { name: "Save" }))

    await waitFor(() => {
      expect(mockSetDelegationSettings).toHaveBeenCalledWith({
        enabled: true,
        depth_limit: 1,
        parallel_limit: 20,
        agent_defaults: {},
      })
    })
  })

  it("is the same form on the phone", async () => {
    mockGetDelegationSettings.mockResolvedValue(
      settings({ enabled: true, parallel_limit: 12 })
    )
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MobileUiProvider>
          <DelegationSettingsSection />
        </MobileUiProvider>
      </NextIntlClientProvider>
    )
    await loaded()
    expect(screen.getByLabelText("Sub-agents running at once")).toHaveValue(12)
    expect(screen.getByLabelText("Maximum delegation depth")).toBeEnabled()
  })

  it("saves the depth_limit and enabled flag", async () => {
    // Depth input is disabled while `enabled` is false (the production
    // default), so this flow explicitly opts in.
    mockGetDelegationSettings.mockResolvedValue(settings({ enabled: true }))
    mockSetDelegationSettings.mockImplementation(async (next) => next)

    renderWithIntl()
    await loaded()

    const depthInput = screen.getByLabelText("Maximum delegation depth")
    fireEvent.change(depthInput, { target: { value: "5" } })
    fireEvent.click(screen.getByRole("button", { name: "Save" }))

    await waitFor(() => {
      expect(mockSetDelegationSettings).toHaveBeenCalledWith({
        enabled: true,
        depth_limit: 5,
        parallel_limit: 8,
        agent_defaults: {},
      })
    })
  })

  it("reflects backend default (disabled): switch off, depth input disabled", async () => {
    // Regression for the "default off" UX guarantee: when persistence has
    // never been written, the backend returns `enabled: false` and the
    // panel must surface that. Switch un-checked + depth input disabled
    // is what blocks the user from changing depth/agent-defaults before
    // they consciously opt in.
    mockGetDelegationSettings.mockResolvedValue(settings())

    renderWithIntl()
    await loaded()

    const depthInput = screen.getByLabelText(
      "Maximum delegation depth"
    ) as HTMLInputElement
    const enableSwitch = screen.getByLabelText(
      "Enable delegation"
    ) as HTMLButtonElement

    expect(enableSwitch).toHaveAttribute("data-state", "unchecked")
    expect(depthInput).toBeDisabled()
  })
})

describe("DelegationSettingsSection — tabs and the saved record", () => {
  const tab = (name: RegExp) => screen.getByRole("tab", { name })
  const dotOn = (name: RegExp) =>
    within(tab(name)).queryByRole("img", { name: "Unsaved changes" })
  it("shows the save bar on both tabs; the assistants moved to their page", async () => {
    mockGetDelegationSettings.mockResolvedValue(settings({ enabled: true }))
    const user = userEvent.setup()
    renderWithIntl()
    await screen.findByLabelText("Enable delegation")
    expect(screen.getByRole("button", { name: "Save" })).toBeInTheDocument()
    expect(
      screen.getByText('Assistants: in the sidebar\'s "Assistants" group')
    ).toBeInTheDocument()

    await user.click(tab(/^Agent defaults/))
    expect(screen.getByRole("button", { name: "Save" })).toBeInTheDocument()
    expect(screen.queryByRole("tab", { name: /^Assistants/ })).toBeNull()
  })

  it("explains the disabled agent defaults while the switch is off, and leads to it", async () => {
    mockGetDelegationSettings.mockResolvedValue(settings({ enabled: false }))
    const user = userEvent.setup()
    renderWithIntl()
    await loaded()

    await user.click(tab(/^Agent defaults/))
    const notice = /Turn it on to edit these defaults/
    expect(screen.getByText(notice)).toBeInTheDocument()
    await user.click(screen.getByRole("button", { name: "Go to General" }))
    expect(tab(/^General/)).toHaveAttribute("data-state", "active")

    // Switched on — saved or not — the defaults can be edited.
    await user.click(screen.getByLabelText("Enable delegation"))
    await user.click(tab(/^Agent defaults/))
    expect(screen.queryByText(notice)).toBeNull()
  })

  it("marks a tab with unsaved changes", async () => {
    mockGetDelegationSettings.mockResolvedValue(settings({ enabled: true }))
    const user = userEvent.setup()
    renderWithIntl()
    await loaded()
    const depth = screen.getByLabelText("Maximum delegation depth")
    expect(dotOn(/^General/)).toBeNull()

    fireEvent.change(depth, { target: { value: "4" } })
    expect(dotOn(/^General/)).not.toBeNull()
    expect(dotOn(/^Agent defaults/)).toBeNull()

    await user.click(tab(/^Agent defaults/))
    await user.click(tab(/^General/))
    expect(screen.getByLabelText("Maximum delegation depth")).toHaveValue(4)

    // Putting the value back clears the mark.
    fireEvent.change(screen.getByLabelText("Maximum delegation depth"), {
      target: { value: "1" },
    })
    expect(dotOn(/^General/)).toBeNull()
  })

  it("compares the form with what is saved, not with what it first read", async () => {
    mockGetDelegationSettings.mockResolvedValue(settings({ enabled: true }))
    renderWithIntl()
    await loaded()
    const toggle = screen.getByLabelText("Enable delegation")

    // Switched off but not saved: an unsaved change.
    fireEvent.click(toggle)
    expect(dotOn(/^General/)).not.toBeNull()

    // Switched off elsewhere: the form now matches what is saved.
    act(() => delegationHandler?.(settings({ enabled: false })))
    await waitFor(() => expect(dotOn(/^General/)).toBeNull())
  })

  it("keeps a broadcast that overtook the first load", async () => {
    let answerLoad: (s: DelegationSettings) => void = () => {}
    mockGetDelegationSettings.mockReturnValue(
      new Promise((resolve) => {
        answerLoad = resolve
      })
    )
    renderWithIntl()
    await waitFor(() => expect(delegationHandler).toBeDefined())

    // The status-bar popover switches delegation on while this window's read
    // is out; the read answers from before it.
    act(() => delegationHandler?.(settings({ enabled: true, depth_limit: 3 })))
    await act(async () =>
      answerLoad(settings({ enabled: false, depth_limit: 3 }))
    )

    expect(screen.getByLabelText("Enable delegation")).toHaveAttribute(
      "data-state",
      "checked"
    )
    expect(screen.getByLabelText("Maximum delegation depth")).toHaveValue(3)
    expect(dotOn(/^General/)).toBeNull()
    expect(dotOn(/^Agent defaults/)).toBeNull()
  })

  it("follows what another client saved, and saves it back unchanged", async () => {
    mockGetDelegationSettings.mockResolvedValue(settings({ enabled: true }))
    mockSetDelegationSettings.mockImplementation(async (next) => next)
    renderWithIntl()
    await loaded()

    const defaults = { codex: { mode_id: "plan", config_values: {} } }
    act(() =>
      delegationHandler?.(
        settings({
          enabled: true,
          parallel_limit: 20,
          agent_defaults: defaults,
        })
      )
    )
    expect(screen.getByLabelText("Sub-agents running at once")).toHaveValue(20)
    expect(dotOn(/^General/)).toBeNull()

    fireEvent.change(screen.getByLabelText("Maximum delegation depth"), {
      target: { value: "4" },
    })
    fireEvent.click(screen.getByRole("button", { name: "Save" }))
    await waitFor(() =>
      expect(mockSetDelegationSettings).toHaveBeenCalledWith({
        enabled: true,
        depth_limit: 4,
        parallel_limit: 20,
        agent_defaults: defaults,
      })
    )
  })

  it("keeps a field the user is editing when another client saves", async () => {
    mockGetDelegationSettings.mockResolvedValue(settings({ enabled: true }))
    renderWithIntl()
    await loaded()
    const parallel = screen.getByLabelText("Sub-agents running at once")
    fireEvent.change(parallel, { target: { value: "12" } })

    act(() =>
      delegationHandler?.(
        settings({ enabled: true, depth_limit: 3, parallel_limit: 20 })
      )
    )
    expect(parallel).toHaveValue(12)
    expect(screen.getByLabelText("Maximum delegation depth")).toHaveValue(3)
    expect(dotOn(/^General/)).not.toBeNull()
  })

  it("doesn't let a late first read undo a newer broadcast", async () => {
    let answerLoad: (s: DelegationSettings) => void = () => {}
    mockGetDelegationSettings.mockReturnValue(
      new Promise((resolve) => {
        answerLoad = resolve
      })
    )
    renderWithIntl()
    await waitFor(() => expect(delegationHandler).toBeDefined())
    act(() =>
      delegationHandler?.(settings({ enabled: true, parallel_limit: 20 }))
    )
    await act(async () =>
      answerLoad(settings({ enabled: true, parallel_limit: 8 }))
    )
    expect(screen.getByLabelText("Sub-agents running at once")).toHaveValue(20)
  })

  it("keeps the edits when a save fails, whatever was broadcast meanwhile", async () => {
    mockGetDelegationSettings.mockResolvedValue(settings({ enabled: true }))
    let failSave: (error: Error) => void = () => {}
    mockSetDelegationSettings.mockReturnValue(
      new Promise((_, reject) => {
        failSave = reject
      })
    )
    renderWithIntl()
    await loaded()
    const parallel = screen.getByLabelText("Sub-agents running at once")
    fireEvent.change(parallel, { target: { value: "12" } })
    fireEvent.click(screen.getByRole("button", { name: "Save" }))
    act(() =>
      delegationHandler?.(
        settings({ enabled: true, depth_limit: 3, parallel_limit: 20 })
      )
    )
    await act(async () => failSave(new Error("offline")))
    expect(parallel).toHaveValue(12)
    expect(screen.getByLabelText("Maximum delegation depth")).toHaveValue(3)
  })

  /** A broadcast that landed while a save was out can be OLDER than the save:
   * the popover's flip committed just before it. The save's own values stay,
   * and its own broadcast — which comes after, broadcasts arrive in commit
   * order — settles the switch and the saved record. */
  it("keeps the saved values when an older broadcast lands during the save", async () => {
    mockGetDelegationSettings.mockResolvedValue(settings({ enabled: true }))
    let answerSave: (s: DelegationSettings) => void = () => {}
    mockSetDelegationSettings.mockReturnValue(
      new Promise((resolve) => {
        answerSave = resolve
      })
    )
    renderWithIntl()
    await loaded()
    const depth = screen.getByLabelText("Maximum delegation depth")
    fireEvent.change(depth, { target: { value: "5" } })
    fireEvent.click(screen.getByRole("button", { name: "Save" }))

    // The popover's flip, committed just before this save (so the save then
    // wrote its own switch back over it).
    act(() => delegationHandler?.(settings({ enabled: false, depth_limit: 1 })))
    await act(async () =>
      answerSave(settings({ enabled: true, depth_limit: 5 }))
    )
    // The depth just saved is not rolled back to the older broadcast's.
    expect(screen.getByLabelText("Maximum delegation depth")).toHaveValue(5)

    // The save's own broadcast settles the rest.
    act(() => delegationHandler?.(settings({ enabled: true, depth_limit: 5 })))
    expect(screen.getByLabelText("Enable delegation")).toHaveAttribute(
      "data-state",
      "checked"
    )
    expect(dotOn(/^General/)).toBeNull()
    expect(dotOn(/^Agent defaults/)).toBeNull()
  })

  it("keeps a broadcast that overtook a save's reply", async () => {
    mockGetDelegationSettings.mockResolvedValue(settings({ enabled: true }))
    let answerSave: (s: DelegationSettings) => void = () => {}
    mockSetDelegationSettings.mockReturnValue(
      new Promise((resolve) => {
        answerSave = resolve
      })
    )
    renderWithIntl()
    await loaded()
    const depth = screen.getByLabelText("Maximum delegation depth")
    fireEvent.change(depth, { target: { value: "3" } })
    fireEvent.click(screen.getByRole("button", { name: "Save" }))

    // The save's own broadcast, then the status-bar popover switching
    // delegation off — both before the reply.
    act(() => delegationHandler?.(settings({ enabled: true, depth_limit: 3 })))
    act(() => delegationHandler?.(settings({ enabled: false, depth_limit: 3 })))
    await act(async () =>
      answerSave(settings({ enabled: true, depth_limit: 3 }))
    )

    // The reply does not switch it back on.
    expect(screen.getByLabelText("Enable delegation")).toHaveAttribute(
      "data-state",
      "unchecked"
    )
    expect(dotOn(/^General/)).toBeNull()
  })

  it("saves the source a sub-agent runs on", async () => {
    registry.agents = [{ agent_type: "codex", enabled: true, available: true }]
    vi.mocked(listSources).mockResolvedValue([
      testSources("codex", [
        testSource("codex"),
        testSource("codex@work", "Work"),
      ]),
    ])
    mockGetDelegationSettings.mockResolvedValue(
      settings({
        enabled: true,
        agent_defaults: {
          codex: {
            agent_instance: "codex@work",
            config_values: { effort: "high" },
          },
        },
      })
    )
    mockSetDelegationSettings.mockImplementation(async (v) => v)
    const user = userEvent.setup()
    renderWithIntl()
    await loaded()
    await user.click(screen.getByRole("tab", { name: /^Agent defaults/ }))
    const source = await screen.findByRole("combobox", { name: "Connection" })
    expect(source).toHaveTextContent("Work")
    expect(dotOn(/^Agent defaults/)).toBeNull()

    await user.click(source)
    await user.click(
      await screen.findByRole("option", { name: "Same as terminal" })
    )
    // The source alone is a change to save.
    expect(dotOn(/^Agent defaults/)).not.toBeNull()
    await user.click(screen.getByRole("button", { name: "Save" }))
    await waitFor(() =>
      expect(mockSetDelegationSettings).toHaveBeenCalledWith(
        expect.objectContaining({
          agent_defaults: {
            codex: {
              agent_instance: "codex",
              config_values: { effort: "high" },
            },
          },
        })
      )
    )
  })
})
