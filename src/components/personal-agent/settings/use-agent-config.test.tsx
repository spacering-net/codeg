import { useEffect } from "react"
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  refreshAgentInstances,
  resetAgentInstancesForTest,
} from "@/components/agents/instance-picker/use-agent-instances"
import enMessages from "@/i18n/messages/en.json"
import type { InstanceSummary } from "@/lib/agent-contract"
import type { AssistantAgentConfig } from "@/lib/types"

// The agents' accounts: not read unless a test says, so a pick is kept as
// it is.
const accounts = vi.hoisted(() => {
  const unread = () => new Promise<InstanceSummary[]>(() => {})
  return { unread, listAgentInstances: vi.fn(unread) }
})
vi.mock("@/lib/api/agent-instances", () => ({
  listAgentInstances: accounts.listAgentInstances,
}))
vi.mock("@/lib/platform", async (orig) => ({
  ...(await orig<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))

vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({
    agents: [
      { agent_type: "claude_code", enabled: true, available: true },
      { agent_type: "codex", enabled: true, available: true },
    ],
  }),
}))
// One option, `model`, the agent offers; its row a button that picks
// "haiku".
vi.mock("@/components/settings/required-agent-options", () => ({
  RequiredOptionsSection: ({
    gate,
    renderRow,
  }: {
    gate: { rows: { id: string }[] }
    renderRow: (row: { id: string }) => React.ReactNode
  }) => <>{gate.rows.map((row) => renderRow(row))}</>,
  useRequiredOptionsGate: () => ({
    gate: { kind: "ready", rows: [{ kind: "select", id: "model" }] },
    probe: { loading: false, reload: vi.fn() },
  }),
}))
vi.mock("@/components/settings/agent-options-editor", () => ({
  OptionBlock: ({ children }: { children: React.ReactNode }) => children,
  RequiredOptionRow: ({
    row,
    onChange,
  }: {
    row: { id: string }
    onChange: (value: string) => void
  }) => (
    <button
      type="button"
      data-testid={`row-${row.id}`}
      onClick={() => onChange("haiku")}
    />
  ),
  optionValueLabel: (_row: unknown, value: string) => value,
}))
vi.mock("@/components/settings/assistant-agent-config", async (orig) => {
  const real =
    await orig<typeof import("@/components/settings/assistant-agent-config")>()
  return {
    ...real,
    // The config as the picks make it, names aside.
    buildAgentConfig: ({
      agentType,
      selection,
    }: {
      agentType: string
      selection: {
        modeId: string | null
        configValues: Record<string, string>
      }
    }) => ({
      agent_type: agentType,
      agent_options: {
        mode_id: selection.modeId,
        config_values: selection.configValues,
      },
      label_snapshot: { agent: agentType, mode: null, options: [] },
    }),
    effectivePick: (
      row: { id: string },
      selection: { configValues: Record<string, string> }
    ) => selection.configValues[row.id] ?? null,
    missingRows: () => [],
    rowMark: () => null,
  }
})

import { useAgentConfig, type AgentConfigEditor } from "./use-agent-config"

const ON_WORK: AssistantAgentConfig = {
  agent_type: "claude_code",
  agent_instance: "claude_code@work",
  agent_options: { mode_id: null, config_values: { model: "sonnet" } },
  label_snapshot: { agent: "Claude Code", mode: null, options: [] },
}

let editor: AgentConfigEditor

function Harness({
  saved,
  revision,
}: {
  saved: AssistantAgentConfig | null
  revision?: number
}) {
  const current = useAgentConfig({
    saved,
    revision,
    disabled: false,
    missingText: (count) => `${count} to pick`,
  })
  useEffect(() => {
    editor = current
  })
  return <>{current.options}</>
}

function mount(saved: AssistantAgentConfig | null, revision?: number) {
  const tree = (config: AssistantAgentConfig | null, at?: number) => (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <Harness saved={config} revision={at} />
    </NextIntlClientProvider>
  )
  const { rerender } = render(tree(saved, revision))
  /** What is stored changed: read again at `at`. */
  return (config: AssistantAgentConfig | null, at: number) =>
    rerender(tree(config, at))
}

function saved(): AssistantAgentConfig | null {
  let result: ReturnType<AgentConfigEditor["toSave"]> | null = null
  act(() => {
    result = editor.toSave()
  })
  const done = result as ReturnType<AgentConfigEditor["toSave"]> | null
  if (!done || !done.ok) throw new Error("not savable")
  return done.config
}

beforeEach(() => {
  resetAgentInstancesForTest()
  accounts.listAgentInstances.mockImplementation(accounts.unread)
})

afterEach(() => {
  cleanup()
  resetAgentInstancesForTest()
})

describe("useAgentConfig's account", () => {
  it("holds the stored account, or the default one with none stored", () => {
    mount(ON_WORK)
    expect(editor.instance).toBe("claude_code@work")
    cleanup()
    mount({ ...ON_WORK, agent_instance: undefined })
    expect(editor.instance).toBe("claude_code")
    cleanup()
    mount(null)
    expect(editor.instance).toBeNull()
  })

  it("leaves the account out of a save that changed only an option: the backend keeps it", () => {
    mount(ON_WORK)
    fireEvent.click(screen.getByTestId("row-model"))
    const config = saved()
    expect(config).not.toBeNull()
    expect(config!.agent_options.config_values).toEqual({ model: "haiku" })
    expect(config).not.toHaveProperty("agent_instance")
  })

  it("resets the account to the new agent's default when the agent changes, naming the bare kind", () => {
    mount(ON_WORK)
    act(() => editor.pickAgent("codex"))
    expect(editor.instance).toBe("codex")
    expect(saved()).toMatchObject({
      agent_type: "codex",
      agent_instance: "codex",
    })
  })

  it("sends another account of the same agent with its options as saved", () => {
    mount(ON_WORK)
    expect(editor.touched).toBe(false)
    act(() => editor.pickInstance("claude_code"))
    expect(editor.touched).toBe(true)
    expect(editor.instance).toBe("claude_code")
    expect(saved()).toEqual({ ...ON_WORK, agent_instance: "claude_code" })
  })

  it("sends the account picked along with an option changed", () => {
    mount({ ...ON_WORK, agent_instance: undefined })
    act(() => editor.pickInstance("claude_code@work"))
    fireEvent.click(screen.getByTestId("row-model"))
    expect(saved()).toMatchObject({
      agent_instance: "claude_code@work",
      agent_options: { config_values: { model: "haiku" } },
    })
  })

  it("sends nothing while nothing changed, and nothing of the account once a save settled it", () => {
    mount(ON_WORK)
    expect(saved()).toBeNull()
    act(() => editor.pickInstance("claude_code"))
    act(() => editor.settle())
    // The pick still shows until what is stored catches up…
    expect(editor.instance).toBe("claude_code")
    // …and an option edited after leaves the account out again.
    fireEvent.click(screen.getByTestId("row-model"))
    expect(saved()).not.toHaveProperty("agent_instance")
  })

  it("keeps what a save answered until what is stored catches up: an account changed meanwhile keeps the options just saved", () => {
    const update = mount(ON_WORK, 1)
    fireEvent.click(screen.getByTestId("row-model"))
    const answered = saved()!
    expect(answered.agent_options.config_values).toEqual({ model: "haiku" })
    act(() =>
      editor.settle({
        config: { ...answered, agent_instance: "claude_code@work" },
        revision: 2,
      })
    )
    // The page's read of it is still the one from before the save.
    act(() => editor.pickInstance("claude_code"))
    const second = saved()!
    expect(second).toMatchObject({
      agent_instance: "claude_code",
      agent_options: { config_values: { model: "haiku" } },
    })
    act(() => editor.settle({ config: second, revision: 3 }))
    // Read past the save's revision, the account changed elsewhere: shown,
    // not masked by the pick made here before.
    update({ ...second, agent_instance: "claude_code@side" }, 4)
    expect(editor.instance).toBe("claude_code@side")
  })

  it("lets a later read show through once a save's answer was taken", () => {
    const update = mount(ON_WORK, 1)
    act(() => editor.pickInstance("claude_code"))
    const answered = saved()!
    act(() => editor.settle({ config: answered, revision: 2 }))
    expect(editor.instance).toBe("claude_code")
    update({ ...ON_WORK, agent_instance: "claude_code@side" }, 2)
    expect(editor.instance).toBe("claude_code@side")
    // Nothing changed here since: nothing to send.
    expect(saved()).toBeNull()
  })

  it("keeps the account picked when it is deleted before the save", async () => {
    accounts.listAgentInstances.mockResolvedValue([
      { id: "claude_code", name: "Claude Code", enabled: true },
      { id: "claude_code@work", name: "Work", enabled: true },
    ])
    mount({ ...ON_WORK, agent_instance: undefined })
    await act(() => refreshAgentInstances())
    act(() => editor.pickInstance("claude_code@work"))
    expect(editor.instance).toBe("claude_code@work")
    // Deleted in the settings meanwhile.
    accounts.listAgentInstances.mockResolvedValue([
      { id: "claude_code", name: "Claude Code", enabled: true },
    ])
    await act(() => refreshAgentInstances())
    expect(editor.instance).toBe("claude_code@work")
    expect(saved()).toMatchObject({ agent_instance: "claude_code@work" })
    // The default one only once it is picked.
    act(() => editor.pickInstance("claude_code"))
    expect(saved()).toMatchObject({ agent_instance: "claude_code" })
  })

  it("still leaves a stored account it was not asked to change out, even one deleted", async () => {
    accounts.listAgentInstances.mockResolvedValue([
      { id: "claude_code", name: "Claude Code", enabled: true },
    ])
    mount({ ...ON_WORK, agent_instance: "claude_code@gone" })
    await act(() => refreshAgentInstances())
    fireEvent.click(screen.getByTestId("row-model"))
    expect(saved()).not.toHaveProperty("agent_instance")
  })
})
