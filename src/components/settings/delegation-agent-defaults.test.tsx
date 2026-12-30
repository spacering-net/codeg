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
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type {
  AcpAgentInfo,
  AgentOptionsSnapshot,
  AgentType,
  DelegationAgentDefaults,
  SessionConfigSelectGroupInfo,
  SessionConfigSelectOptionInfo,
} from "@/lib/types"

const describeAgentOptions = vi.hoisted(() => vi.fn())
const agents = vi.hoisted(() => ({ list: [] as unknown[] }))

vi.mock("@/lib/api", () => ({ describeAgentOptions }))
// The sources the pickers offer: none unless a test says.
vi.mock("@/lib/api/sources", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/sources")>()),
  listSources: vi.fn(),
}))
vi.mock("@/lib/platform", async (orig) => ({
  ...(await orig<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({ agents: agents.list, fresh: true, refresh: () => {} }),
}))

import {
  DelegationAgentDefaultsPanel,
  type DelegationAgentDefaultsPanelProps,
} from "./delegation-agent-defaults"
import {
  testSource,
  testSources,
} from "@/components/agents/source-picker/test-fixtures"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import { listSources } from "@/lib/api/sources"
import { resetSourcesForTest } from "@/stores/sources-store"

type Defaults = Partial<Record<AgentType, DelegationAgentDefaults>>

function agent(
  agentType: AgentType,
  patch: Partial<AcpAgentInfo> = {}
): AcpAgentInfo {
  return {
    agent_type: agentType,
    name: agentType,
    enabled: true,
    available: true,
    sort_order: 0,
    ...patch,
  } as AcpAgentInfo
}

/** The registry the panel lists, in the user's order: one disabled agent
 *  (not a delegation target) and one not installed. */
const REGISTRY = [
  agent("claude_code"),
  agent("codex"),
  agent("gemini", { enabled: false }),
  agent("cline", { available: false }),
]

beforeEach(() => {
  agents.list = REGISTRY
  resetSourcesForTest()
  vi.mocked(listSources).mockReset().mockResolvedValue([])
})

/** A probe answer whose effort default is named after `tag`, so the
 *  "Agent default: …" hint on screen says which answer is showing. */
function answer(tag: string): AgentOptionsSnapshot {
  return {
    modes: null,
    config_options: [
      {
        id: "effort",
        name: "Effort",
        description: null,
        category: "thought_level",
        kind: {
          type: "select",
          current_value: `${tag}-effort`,
          options: [
            {
              value: `${tag}-effort`,
              name: `${tag} effort`,
              description: null,
            },
          ],
          groups: [],
        },
      },
    ],
    available_commands: [],
  }
}

function panel(
  value: Defaults,
  onChange: (next: Defaults) => void = () => {},
  props: Partial<DelegationAgentDefaultsPanelProps> = {}
) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <DelegationAgentDefaultsPanel
        value={value}
        onChange={onChange}
        {...props}
      />
    </NextIntlClientProvider>
  )
}

/** The option rows' controls, top to bottom (the agent picker left out). */
const optionRows = () =>
  screen
    .getAllByRole("combobox")
    .map((combobox) => combobox.getAttribute("aria-label"))
    .filter((name) => name !== "Agent")

/** Picks an agent with plain events, which a fake clock does not stall. */
function chooseAgent(name: string) {
  fireEvent.keyDown(screen.getByRole("combobox", { name: "Agent" }), {
    key: "Enter",
  })
  fireEvent.click(
    within(screen.getByRole("listbox")).getByRole("option", { name })
  )
}

/** A probe answer listing `effort` before the model, effort's default named
 *  after the model it was probed for. */
function modelAnswer(
  model: string | null,
  models: string[],
  unapplied: string[] = []
): AgentOptionsSnapshot {
  const effort = `${model ?? "no-model"}-effort`
  return {
    modes: null,
    config_options: [
      {
        id: "effort",
        name: "Effort",
        description: null,
        category: "thought_level",
        kind: {
          type: "select",
          current_value: effort,
          options: [choice(effort, effort)],
          groups: [],
        },
      },
      {
        id: "model",
        name: "Model",
        description: null,
        category: "model",
        kind: {
          type: "select",
          current_value: models[0],
          options: models.map((m) => choice(m, m)),
          groups: [],
        },
      },
    ],
    available_commands: [],
    unapplied_config_ids: unapplied,
  }
}

const choice = (value: string, name: string) => ({
  value,
  name,
  description: null,
})

/** A probe answer holding one select option. */
function selectAnswer(
  id: string,
  category: string,
  currentValue: string,
  options: SessionConfigSelectOptionInfo[],
  groups: SessionConfigSelectGroupInfo[] = []
): AgentOptionsSnapshot {
  return {
    modes: null,
    config_options: [
      {
        id,
        name: id,
        description: null,
        category,
        kind: { type: "select", current_value: currentValue, options, groups },
      },
    ],
    available_commands: [],
  }
}

/** Real-clock waits for a probe to land: past the panel's 250ms debounce, on
 *  a machine a full run keeps busy — the default 1s does not leave enough. */
const PROBED = { timeout: 5000 }

/** Past the panel's 250ms debounce, settling the probe's promise chain. */
async function settle() {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(300)
  })
}

// The panel's snapshot cache lives in module scope for 30s, so every test
// probes ids no other test uses.
const unique = () => Math.random().toString(36).slice(2)

describe("DelegationAgentDefaultsPanel probes", () => {
  beforeEach(() => {
    vi.useFakeTimers()
    describeAgentOptions.mockReset()
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  /** opencode lists `effort` per model: the options shown beside a saved model
   *  have to be that model's, so changing it re-probes with it applied. */
  it("probes with the saved model and re-probes when it changes", async () => {
    describeAgentOptions.mockImplementation(
      (_agent: AgentType, _dir: string | null, cfg: { model: string } | null) =>
        Promise.resolve(answer(cfg?.model ?? "no-model"))
    )
    const first = `model-a-${unique()}`
    const second = `model-b-${unique()}`
    const saved = (model: string): Defaults => ({
      claude_code: { config_values: { model } },
    })

    const { rerender } = render(panel(saved(first)))
    await settle()
    expect(describeAgentOptions).toHaveBeenLastCalledWith(
      "claude_code",
      null,
      { model: first },
      null
    )
    expect(
      screen.getByText(`Agent default: ${first} effort`)
    ).toBeInTheDocument()

    rerender(panel(saved(second)))
    await settle()
    expect(describeAgentOptions).toHaveBeenCalledTimes(2)
    expect(describeAgentOptions).toHaveBeenLastCalledWith(
      "claude_code",
      null,
      { model: second },
      null
    )
    expect(
      screen.getByText(`Agent default: ${second} effort`)
    ).toBeInTheDocument()

    // Back to a model probed moments ago: served from the cache, no new probe.
    rerender(panel(saved(first)))
    await settle()
    expect(describeAgentOptions).toHaveBeenCalledTimes(2)
    expect(
      screen.getByText(`Agent default: ${first} effort`)
    ).toBeInTheDocument()
  })

  it("refetches the least recently used snapshot after probing 33 models", async () => {
    describeAgentOptions.mockImplementation(
      (_agent: AgentType, _dir: string | null, cfg: { model: string } | null) =>
        Promise.resolve(answer(cfg?.model ?? "no-model"))
    )
    const prefix = `delegation-cache-${unique()}`
    const model = (index: number) => `${prefix}-${index}`
    const saved = (index: number): Defaults => ({
      claude_code: { config_values: { model: model(index) } },
    })
    const { rerender } = render(panel(saved(0)))
    await settle()

    async function select(index: number) {
      rerender(panel(saved(index)))
      await settle()
    }

    for (let index = 1; index < 32; index++) {
      await select(index)
    }
    expect(describeAgentOptions).toHaveBeenCalledTimes(32)

    await select(0)
    await select(32)
    expect(describeAgentOptions).toHaveBeenCalledTimes(33)

    await select(0)
    expect(describeAgentOptions).toHaveBeenCalledTimes(33)

    await select(1)
    expect(describeAgentOptions).toHaveBeenCalledTimes(34)
    expect(describeAgentOptions).toHaveBeenLastCalledWith(
      "claude_code",
      null,
      { model: model(1) },
      null
    )
  })

  /** An expired snapshot is never served, so it must not hold a slot a fresh
   *  one would lose — even when it was read more recently than that one. */
  it("evicts expired snapshots before fresh ones", async () => {
    describeAgentOptions.mockImplementation(
      (_agent: AgentType, _dir: string | null, cfg: { model: string } | null) =>
        Promise.resolve(answer(cfg?.model ?? "no-model"))
    )
    const prefix = `delegation-expiry-${unique()}`
    const model = (index: number) => `${prefix}-${index}`
    const saved = (index: number): Defaults => ({
      claude_code: { config_values: { model: model(index) } },
    })
    const { rerender } = render(panel(saved(0)))
    await settle()

    async function select(index: number) {
      rerender(panel(saved(index)))
      await settle()
    }

    await act(async () => {
      await vi.advanceTimersByTimeAsync(15_000)
    })
    for (let index = 1; index < 32; index++) {
      await select(index)
    }
    // Model 0 is still fresh: read now, it becomes the most recently used.
    await select(0)
    expect(describeAgentOptions).toHaveBeenCalledTimes(32)

    // Model 0 expires; models 1..31 are still fresh.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(6_000)
    })
    await select(32)
    expect(describeAgentOptions).toHaveBeenCalledTimes(33)

    await select(1)
    expect(describeAgentOptions).toHaveBeenCalledTimes(33)
  })

  /** A tab served from the cache must not be overwritten by the answer of a
   *  probe the user already left — that answer is another agent's options. */
  it("drops a probe answer that lands after a cache hit replaced it", async () => {
    const claudeModel = `claude-${unique()}`
    let answerCodex: (snapshot: AgentOptionsSnapshot) => void = () => {}
    describeAgentOptions.mockImplementation((agent: AgentType) =>
      agent === "codex"
        ? new Promise<AgentOptionsSnapshot>((resolve) => {
            answerCodex = resolve
          })
        : Promise.resolve(answer(claudeModel))
    )

    render(panel({ claude_code: { config_values: { model: claudeModel } } }))
    await settle()
    expect(
      screen.getByText(`Agent default: ${claudeModel} effort`)
    ).toBeInTheDocument()

    // Codex's probe is still running when the user goes back to Claude Code,
    // whose snapshot is cached.
    chooseAgent("Codex")
    await settle()
    expect(describeAgentOptions).toHaveBeenLastCalledWith(
      "codex",
      null,
      null,
      null
    )
    chooseAgent("Claude Code")
    await settle()
    expect(
      screen.getByText(`Agent default: ${claudeModel} effort`)
    ).toBeInTheDocument()

    await act(async () => {
      answerCodex(answer("codex"))
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(
      screen.getByText(`Agent default: ${claudeModel} effort`)
    ).toBeInTheDocument()
    expect(screen.queryByText("Agent default: codex effort")).toBeNull()
  })

  /** Values carrying a `provider/` prefix must read like the composer's
   *  picker: the provider becomes the group header and the rows keep the bare
   *  model name — two providers offering the SAME model id are otherwise
   *  indistinguishable in a flat list. */
  it("groups a prefixed model option by provider and strips the prefix", async () => {
    // Real timers: this test opens the Radix Select with userEvent.
    vi.useRealTimers()
    const tag = unique()
    const chanA = `Channel A ${tag}`
    const chanB = `Channel B ${tag}`
    describeAgentOptions.mockResolvedValue({
      modes: null,
      config_options: [
        {
          id: "model",
          name: "Model",
          description: null,
          category: "model",
          kind: {
            type: "select",
            current_value: `${chanA}/glm-5`,
            options: [
              {
                value: `${chanA}/glm-5`,
                name: `${chanA}/glm-5`,
                description: null,
              },
              {
                value: `${chanA}/glm-6`,
                name: `${chanA}/glm-6`,
                description: null,
              },
              {
                value: `${chanB}/glm-5`,
                name: `${chanB}/glm-5`,
                description: null,
              },
            ],
            groups: [],
          },
        },
      ],
      available_commands: [],
    } satisfies AgentOptionsSnapshot)

    const user = userEvent.setup()
    const onChange = vi.fn()
    render(
      panel(
        { claude_code: { config_values: { model: `${chanA}/glm-5` } } },
        onChange
      )
    )

    // The hint keeps the full channel-qualified default (the header can't
    // carry the channel there)…
    await screen.findByText(`Agent default: ${chanA}/glm-5`, {}, PROBED)
    // …the trigger shows the selected row as the list does…
    const model = screen.getByRole("combobox", { name: "Model" })
    expect(model).toHaveTextContent(/^glm-5$/)

    // …and the picker groups by channel and strips the prefix from rows.
    await user.click(model)
    const list = await screen.findByRole("listbox")
    expect(within(list).getByText(chanA)).toBeInTheDocument()
    expect(within(list).getByText(chanB)).toBeInTheDocument()
    expect(within(list).getAllByText("glm-5")).toHaveLength(2)
    expect(within(list).getByText("glm-6")).toBeInTheDocument()
    expect(within(list).queryByText(`${chanA}/glm-5`)).toBeNull()

    // Picking Channel B's row saves its full id, not the stripped label.
    await user.click(
      within(within(list).getByRole("group", { name: chanB })).getByRole(
        "option",
        { name: "glm-5" }
      )
    )
    expect(onChange).toHaveBeenLastCalledWith({
      claude_code: { config_values: { model: `${chanB}/glm-5` } },
    })
  })

  /** Two providers can both name a row just `glm-5` under `provider/glm-5`
   *  ids. The headers tell the rows apart in the list, but the hint has no
   *  header beside it, so it has to name the provider itself. */
  it("names the provider in the hint when the default's own name is shared", async () => {
    const tag = unique()
    const chanA = `chan-a-${tag}`
    const chanB = `chan-b-${tag}`
    const rows = [
      choice(`${chanA}/glm-5`, "glm-5"),
      choice(`${chanA}/glm-6`, "glm-6"),
      choice(`${chanB}/glm-5`, "glm-5"),
    ]
    // The probe applies the saved model, so it answers with that as current.
    describeAgentOptions.mockImplementation(
      (_agent: AgentType, _dir: string | null, cfg: { model: string } | null) =>
        Promise.resolve(selectAnswer("model", "model", cfg!.model, rows))
    )
    const saved = (model: string): Defaults => ({
      claude_code: { config_values: { model } },
    })

    const { rerender } = render(panel(saved(`${chanB}/glm-5`)))
    await settle()
    expect(
      screen.getByText(`Agent default: ${chanB}/glm-5`)
    ).toBeInTheDocument()

    // A name no other row uses needs no provider.
    rerender(panel(saved(`${chanA}/glm-6`)))
    await settle()
    expect(screen.getByText("Agent default: glm-6")).toBeInTheDocument()
  })

  /** The grouping is the model picker's: any other option keeps a flat list
   *  even when its values contain a slash, and server-provided groups still
   *  render under their own headers. */
  it("leaves non-model and server-grouped options as the agent sent them", async () => {
    vi.useRealTimers()
    const tag = unique()
    const user = userEvent.setup()
    // Distinct saved models keep each probe out of the module-level cache.
    const saved = (model: string): Defaults => ({
      claude_code: { config_values: { model } },
    })

    describeAgentOptions.mockResolvedValueOnce(
      selectAnswer("effort", "thought_level", `low/${tag}`, [
        choice(`low/${tag}`, `low/${tag}`),
        choice(`high/${tag}`, `high/${tag}`),
      ])
    )
    const { unmount } = render(panel(saved(`effort-probe-${tag}`)))
    await screen.findByText(`Agent default: low/${tag}`, {}, PROBED)
    await user.click(screen.getByRole("combobox", { name: "effort" }))
    let list = await screen.findByRole("listbox")
    expect(within(list).queryAllByRole("group")).toHaveLength(0)
    expect(within(list).getByText(`high/${tag}`)).toBeInTheDocument()
    unmount()

    const featured = [choice(`fast-${tag}`, "Fast")]
    const others = [choice(`a/slow-${tag}`, "a/Slow")]
    describeAgentOptions.mockResolvedValueOnce(
      selectAnswer(
        "model",
        "model",
        `fast-${tag}`,
        [...featured, ...others],
        [
          { group: "featured", name: `Featured ${tag}`, options: featured },
          { group: "others", name: `Others ${tag}`, options: others },
        ]
      )
    )
    render(panel(saved(`fast-${tag}`)))
    await screen.findByText("Agent default: Fast", {}, PROBED)
    await user.click(screen.getByRole("combobox", { name: "model" }))
    list = await screen.findByRole("listbox")
    expect(
      within(
        within(list).getByRole("group", { name: `Others ${tag}` })
      ).getByRole("option", { name: "a/Slow" })
    ).toBeInTheDocument()
    expect(
      within(list).getByRole("group", { name: `Featured ${tag}` })
    ).toBeInTheDocument()
  })
})

describe("DelegationAgentDefaultsPanel staleness and switches", () => {
  beforeEach(() => {
    describeAgentOptions.mockReset()
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  /** For the whole debounce window after a model change the snapshot on
   *  screen is the previous model's; a value picked off its other rows would
   *  be stored against the new one. The model row is not one of them: which
   *  models the agent offers does not depend on the one picked. */
  it("keeps only the model offered while the rest is probed for a newly picked one", async () => {
    vi.useFakeTimers()
    const tag = unique()
    const models = [`model-a-${tag}`, `model-b-${tag}`]
    describeAgentOptions.mockImplementation(
      (_agent: AgentType, _dir: string | null, cfg: { model: string } | null) =>
        Promise.resolve(modelAnswer(cfg?.model ?? null, models))
    )
    const saved = (model: string): Defaults => ({
      claude_code: { config_values: { model } },
    })

    const { rerender } = render(panel(saved(models[0])))
    await settle()
    // The model comes first, though the agent lists it second.
    expect(optionRows()).toEqual(["Model", "Effort"])

    rerender(panel(saved(models[1])))
    // Inside the debounce window: the model as just picked, then the loading
    // line in place of the rest.
    expect(optionRows()).toEqual(["Model"])
    expect(screen.getByRole("combobox", { name: "Model" })).toHaveTextContent(
      models[1]
    )
    expect(
      screen.getByText("Loading available options from the agent…")
    ).toBeInTheDocument()

    await settle()
    expect(optionRows()).toEqual(["Model", "Effort"])
    expect(
      screen.getByText(`Agent default: ${models[1]}-effort`)
    ).toBeInTheDocument()
  })

  /** A failed probe for the picked model leaves the model offered, so another
   *  one can be picked without retrying first. */
  it("keeps the model offered when the probe for a picked one fails", async () => {
    vi.useFakeTimers()
    const tag = unique()
    const models = [`model-a-${tag}`, `model-b-${tag}`]
    describeAgentOptions.mockImplementation(
      (
        _agent: AgentType,
        _dir: string | null,
        cfg: { model: string } | null
      ) =>
        cfg?.model === models[1]
          ? Promise.reject(new Error("agent exited"))
          : Promise.resolve(modelAnswer(cfg?.model ?? null, models))
    )
    const saved = (model: string): Defaults => ({
      claude_code: { config_values: { model } },
    })

    const { rerender } = render(panel(saved(models[0])))
    await settle()
    rerender(panel(saved(models[1])))
    await settle()
    expect(
      screen.getByText("Failed to load options: agent exited")
    ).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument()
    expect(optionRows()).toEqual(["Model"])
  })

  /** The agent kept its own model: the options on screen are that model's.
   *  They stay editable (every row may stay on Default), but the user is
   *  told, and can ask again. */
  it("says when the agent did not switch to the saved model, and retries on request", async () => {
    vi.useFakeTimers()
    const model = `model-${unique()}`
    describeAgentOptions.mockResolvedValue({
      ...answer("own"),
      unapplied_config_ids: ["model"],
    })
    render(panel({ claude_code: { config_values: { model } } }))
    await settle()
    expect(
      screen.getByText(/didn't switch to the selected model/)
    ).toBeInTheDocument()
    expect(screen.getByRole("combobox", { name: "Effort" })).toBeEnabled()
    expect(describeAgentOptions).toHaveBeenCalledTimes(1)

    describeAgentOptions.mockResolvedValue({
      ...answer("switched"),
      unapplied_config_ids: [],
    })
    fireEvent.click(screen.getByRole("button", { name: "Retry" }))
    await settle()
    expect(describeAgentOptions).toHaveBeenCalledTimes(2)
    expect(screen.queryByText(/didn't switch to the selected model/)).toBeNull()
    expect(
      screen.getByText("Agent default: switched effort")
    ).toBeInTheDocument()
  })

  /** A switch is tri-state here: Default stores nothing, On and Off are real
   *  overrides — an explicit Off is stored as "false". */
  it("edits a switch as Default / On / Off", async () => {
    const tag = unique()
    describeAgentOptions.mockResolvedValue({
      modes: null,
      config_options: [
        {
          id: `fast-${tag}`,
          name: "Fast",
          description: null,
          category: null,
          kind: { type: "boolean", current_value: true },
        },
      ],
      available_commands: [],
      unapplied_config_ids: [],
    } satisfies AgentOptionsSnapshot)
    const user = userEvent.setup()
    const onChange = vi.fn()
    const { rerender } = render(
      panel({ claude_code: { config_values: { model: `m-${tag}` } } }, onChange)
    )
    await screen.findByText("Agent default: On", {}, PROBED)
    const fast = () => screen.getByRole("combobox", { name: "Fast" })
    expect(fast()).toHaveTextContent("Default (On)")

    await user.click(fast())
    const list = await screen.findByRole("listbox")
    expect(
      within(list)
        .getAllByRole("option")
        .map((o) => o.textContent)
    ).toEqual(["Default (On)", "On", "Off"])
    await user.click(within(list).getByRole("option", { name: "Off" }))
    expect(onChange).toHaveBeenLastCalledWith({
      claude_code: {
        mode_id: undefined,
        config_values: { model: `m-${tag}`, [`fast-${tag}`]: "false" },
      },
    })

    // Back to Default drops the key.
    rerender(
      panel(
        {
          claude_code: {
            config_values: { model: `m-${tag}`, [`fast-${tag}`]: "false" },
          },
        },
        onChange
      )
    )
    expect(fast()).toHaveTextContent("Off")
    await user.click(fast())
    await user.click(
      within(await screen.findByRole("listbox")).getByRole("option", {
        name: "Default (On)",
      })
    )
    expect(onChange).toHaveBeenLastCalledWith({
      claude_code: {
        mode_id: undefined,
        config_values: { model: `m-${tag}` },
      },
    })
  })
})

describe("DelegationAgentDefaultsPanel agent picker and notices", () => {
  beforeEach(() => {
    describeAgentOptions.mockReset()
  })

  /** The agents a delegation can go to, in the user's order — a disabled one
   *  is not in `delegate_to_agent`'s enum — with the ones carrying overrides
   *  marked, so nobody has to open each agent to find them. */
  it("offers the agents that can be delegated to and marks the ones with overrides", async () => {
    describeAgentOptions.mockResolvedValue(answer(`picker-${unique()}`))
    const user = userEvent.setup()
    render(
      panel({
        codex: { config_values: { model: "m", effort: "high" } },
      })
    )
    const picker = screen.getByRole("combobox", { name: "Agent" })
    expect(picker).toHaveTextContent("Claude Code")

    await user.click(picker)
    const list = await screen.findByRole("listbox")
    const offered = within(list).getAllByRole("option")
    expect(offered).toHaveLength(3)
    expect(offered[0]).toHaveAccessibleName("Claude Code")
    expect(offered[1]).toHaveAccessibleName(/^Codex/)
    expect(within(offered[1]).getByText("2 overrides")).toBeInTheDocument()
    expect(offered[2]).toHaveAccessibleName("Cline (not installed)")
    expect(offered[2]).toHaveAttribute("aria-disabled", "true")

    await user.click(offered[1])
    await waitFor(
      () =>
        expect(describeAgentOptions).toHaveBeenLastCalledWith(
          "codex",
          null,
          { model: "m" },
          null
        ),
      PROBED
    )
  })

  it("starts on the first agent that can run", async () => {
    agents.list = [
      agent("cline", { available: false }),
      agent("gemini", { enabled: false }),
      agent("codex"),
      agent("claude_code"),
    ]
    describeAgentOptions.mockResolvedValue(answer(`first-${unique()}`))
    render(panel({}))
    expect(screen.getByRole("combobox", { name: "Agent" })).toHaveTextContent(
      "Codex"
    )
    await waitFor(
      () =>
        expect(describeAgentOptions).toHaveBeenCalledWith(
          "codex",
          null,
          null,
          null
        ),
      PROBED
    )
    expect(describeAgentOptions).toHaveBeenCalledTimes(1)
  })

  /** The warning is about the model, so it sits under the model row, above
   *  the options that may be another model's. */
  it("says right under the model row that the agent did not switch to it", async () => {
    const tag = unique()
    const models = [`own-${tag}`, `picked-${tag}`]
    describeAgentOptions.mockResolvedValue(
      modelAnswer(models[0], models, ["model"])
    )
    render(panel({ claude_code: { config_values: { model: models[1] } } }))
    const warning = await screen.findByText(
      /didn't switch to the selected model/,
      {},
      PROBED
    )
    const model = screen.getByRole("combobox", { name: "Model" })
    const effort = screen.getByRole("combobox", { name: "Effort" })
    expect(
      model.compareDocumentPosition(warning) & Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy()
    expect(
      warning.compareDocumentPosition(effort) & Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy()
  })

  /** An override saved for a value the agent has since withdrawn: the
   *  trigger still says what is stored, the row says it is gone, and Default
   *  clears it. */
  it("shows a stored override the agent no longer offers, and clears it", async () => {
    const tag = unique()
    describeAgentOptions.mockResolvedValue(
      selectAnswer("effort", "thought_level", `low-${tag}`, [
        choice(`low-${tag}`, "Low"),
        choice(`high-${tag}`, "High"),
      ])
    )
    const user = userEvent.setup()
    const onChange = vi.fn()
    render(
      panel(
        {
          claude_code: {
            config_values: { model: `m-${tag}`, effort: `max-${tag}` },
          },
        },
        onChange
      )
    )
    const effort = await screen.findByRole(
      "combobox",
      { name: "effort" },
      PROBED
    )
    expect(effort).toHaveTextContent(`max-${tag}`)
    expect(screen.getByText(`Unavailable (was max-${tag})`)).toBeInTheDocument()

    await user.click(effort)
    await user.click(
      within(await screen.findByRole("listbox")).getByRole("option", {
        name: "Default (Low)",
      })
    )
    expect(onChange).toHaveBeenLastCalledWith({
      claude_code: { config_values: { model: `m-${tag}` } },
    })
  })

  it("says why everything is disabled while multi-agent is off, and leads to General", () => {
    describeAgentOptions.mockReturnValue(new Promise(() => {}))
    const onShowGeneral = vi.fn()
    const { rerender } = render(
      panel({}, () => {}, {
        disabled: true,
        delegationEnabled: false,
        onShowGeneral,
      })
    )
    expect(
      screen.getByText(
        "Multi-Agent Collaboration is off. Turn it on to edit these defaults."
      )
    ).toBeInTheDocument()
    expect(screen.getByRole("combobox", { name: "Agent" })).toBeDisabled()
    fireEvent.click(screen.getByRole("button", { name: "Go to General" }))
    expect(onShowGeneral).toHaveBeenCalledTimes(1)

    // Still loading, or on: nothing to explain.
    rerender(panel({}, () => {}, { disabled: true, delegationEnabled: null }))
    expect(screen.queryByText(/Multi-Agent Collaboration is off/)).toBeNull()
    rerender(panel({}, () => {}, { delegationEnabled: true }))
    expect(screen.queryByText(/Multi-Agent Collaboration is off/)).toBeNull()
  })
})

describe("DelegationAgentDefaultsPanel sources", () => {
  const source = () => screen.queryByRole("combobox", { name: "Connection" })
  /** The kind's own settings and one called Work. */
  const withWork = (kind: string) =>
    testSources(kind, [testSource(kind), testSource(`${kind}@work`, "Work")])
  async function pickSource(name: string) {
    const user = userEvent.setup()
    await waitFor(() => expect(source()).not.toBeNull())
    await user.click(source()!)
    await user.click(await screen.findByRole("option", { name }))
  }

  beforeEach(() => {
    describeAgentOptions.mockReset()
    describeAgentOptions.mockReturnValue(new Promise(() => {}))
    vi.mocked(listSources).mockResolvedValue([withWork("claude_code")])
  })

  it("offers none while the agent has one source", async () => {
    vi.mocked(listSources).mockResolvedValue([
      testSources("claude_code", [testSource("claude_code")]),
    ])
    render(panel({}))
    await waitFor(() => expect(listSources).toHaveBeenCalled())
    await act(async () => {})
    expect(source()).toBeNull()
  })

  it("keeps an entry that only holds a source", async () => {
    const onChange = vi.fn()
    render(panel({}, onChange))
    await pickSource("Work")
    expect(onChange).toHaveBeenLastCalledWith({
      claude_code: { agent_instance: "claude_code@work", config_values: {} },
    })
  })

  it("keeps the source when the last option goes back to the default", async () => {
    // An agent of this test's own: the snapshot cache outlives a test.
    const kind = `custom:${unique()}`
    agents.list = [agent(kind)]
    vi.mocked(listSources).mockResolvedValue([withWork(kind)])
    describeAgentOptions.mockResolvedValue(
      selectAnswer("speed", "other", "fast", [
        choice("fast", "Fast"),
        choice("slow", "Slow"),
      ])
    )
    const onChange = vi.fn()
    render(
      panel(
        {
          [kind]: {
            agent_instance: `${kind}@work`,
            config_values: { speed: "slow" },
          },
        },
        onChange
      )
    )
    const user = userEvent.setup()
    await user.click(
      await screen.findByRole("combobox", { name: "speed" }, PROBED)
    )
    await user.click(
      await screen.findByRole("option", { name: "Default (Fast)" })
    )
    expect(onChange).toHaveBeenLastCalledWith({
      [kind]: { agent_instance: `${kind}@work`, config_values: {} },
    })
  })

  it("probes the options of the source picked", async () => {
    const kind = `custom:${unique()}`
    agents.list = [agent(kind)]
    vi.mocked(listSources).mockResolvedValue([withWork(kind)])
    describeAgentOptions.mockResolvedValue(
      selectAnswer("speed", "other", "fast", [choice("fast", "Fast")])
    )
    const work = {
      [kind]: { agent_instance: `${kind}@work`, config_values: {} },
    }
    const { rerender } = render(panel(work))
    await waitFor(
      () =>
        expect(describeAgentOptions).toHaveBeenLastCalledWith(
          kind,
          null,
          null,
          `${kind}@work`
        ),
      PROBED
    )
    // What the rules pick has its own answer, not the one just cached.
    rerender(panel({}))
    await waitFor(
      () =>
        expect(describeAgentOptions).toHaveBeenLastCalledWith(
          kind,
          null,
          null,
          null
        ),
      PROBED
    )
    expect(describeAgentOptions).toHaveBeenCalledTimes(2)
  })

  it("drops the entry once it is left to the rules again", async () => {
    const onChange = vi.fn()
    render(
      panel(
        {
          claude_code: {
            agent_instance: "claude_code@work",
            config_values: {},
          },
        },
        onChange
      )
    )
    await pickSource("Automatic")
    expect(onChange).toHaveBeenLastCalledWith({})
  })

  it("still shows a source removed since", async () => {
    render(
      panel({
        claude_code: { agent_instance: "claude_code@gone", config_values: {} },
      })
    )
    await waitFor(() => expect(source()).toHaveTextContent("gone"))
  })

  it("is the same row on the phone: the source under its title, at full width", async () => {
    render(
      <MobileUiProvider>
        {panel({
          claude_code: {
            agent_instance: "claude_code@work",
            config_values: {},
          },
        })}
      </MobileUiProvider>
    )
    await waitFor(() => expect(source()).toHaveTextContent("Work"))
    expect(source()!.parentElement!.className).toContain("basis-full")
  })
})
