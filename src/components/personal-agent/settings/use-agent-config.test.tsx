import { useEffect } from "react"
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { AssistantAgentConfig } from "@/lib/types"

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

afterEach(cleanup)

describe("useAgentConfig's source", () => {
  it("holds the stored source, the agent's own settings included, or none", () => {
    mount(ON_WORK)
    expect(editor.source).toBe("claude_code@work")
    cleanup()
    mount({ ...ON_WORK, agent_instance: "claude_code" })
    expect(editor.source).toBe("claude_code")
    cleanup()
    mount({ ...ON_WORK, agent_instance: undefined })
    expect(editor.source).toBeNull()
    cleanup()
    mount(null)
    expect(editor.source).toBeNull()
  })

  it("says the source with a save that changed only an option, so it stays", () => {
    mount(ON_WORK)
    fireEvent.click(screen.getByTestId("row-model"))
    expect(saved()).toMatchObject({
      agent_instance: "claude_code@work",
      agent_options: { config_values: { model: "haiku" } },
    })
  })

  it("leaves another agent picked to its rules", () => {
    mount(ON_WORK)
    act(() => editor.pickAgent("codex"))
    expect(editor.source).toBeNull()
    expect(saved()).toMatchObject({ agent_type: "codex", agent_instance: null })
  })

  it("sends another source of the same agent with its options as saved", () => {
    mount(ON_WORK)
    expect(editor.touched).toBe(false)
    act(() => editor.pickSource(null))
    expect(editor.touched).toBe(true)
    expect(editor.source).toBeNull()
    expect(saved()).toEqual({ ...ON_WORK, agent_instance: null })
  })

  it("sends the source picked along with an option changed", () => {
    mount({ ...ON_WORK, agent_instance: undefined })
    act(() => editor.pickSource("claude_code@work"))
    fireEvent.click(screen.getByTestId("row-model"))
    expect(saved()).toMatchObject({
      agent_instance: "claude_code@work",
      agent_options: { config_values: { model: "haiku" } },
    })
  })

  it("sends nothing while nothing changed, and once a save settled it", () => {
    mount(ON_WORK)
    expect(saved()).toBeNull()
    act(() => editor.pickSource(null))
    act(() => editor.settle())
    // The pick still shows until what is stored catches up.
    expect(editor.source).toBeNull()
    expect(saved()).toBeNull()
  })

  it("keeps what a save answered until what is stored catches up: a source changed meanwhile keeps the options just saved", () => {
    const update = mount(ON_WORK, 1)
    fireEvent.click(screen.getByTestId("row-model"))
    const answered = saved()!
    expect(answered.agent_options.config_values).toEqual({ model: "haiku" })
    act(() => editor.settle({ config: answered, revision: 2 }))
    // The page's read of it is still the one from before the save.
    act(() => editor.pickSource(null))
    const second = saved()!
    expect(second).toMatchObject({
      agent_instance: null,
      agent_options: { config_values: { model: "haiku" } },
    })
    act(() => editor.settle({ config: second, revision: 3 }))
    // Read past the save's revision, the source changed elsewhere: shown,
    // not masked by the pick made here before.
    update({ ...second, agent_instance: "claude_code@side" }, 4)
    expect(editor.source).toBe("claude_code@side")
  })

  it("lets a later read show through once a save's answer was taken", () => {
    const update = mount(ON_WORK, 1)
    act(() => editor.pickSource("claude_code"))
    const answered = saved()!
    act(() => editor.settle({ config: answered, revision: 2 }))
    expect(editor.source).toBe("claude_code")
    update({ ...ON_WORK, agent_instance: "claude_code@side" }, 2)
    expect(editor.source).toBe("claude_code@side")
    // Nothing changed here since: nothing to send.
    expect(saved()).toBeNull()
  })
})
