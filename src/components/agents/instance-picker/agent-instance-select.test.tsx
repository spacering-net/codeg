import { act, cleanup, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import type { InstanceSummary } from "@/lib/agent-contract"
import {
  AGENT_INSTANCES_CHANGED_EVENT,
  listAgentInstances,
} from "@/lib/api/agent-instances"
import { subscribe } from "@/lib/platform"

import { AgentInstanceSelect } from "./agent-instance-select"
import {
  resetAgentInstancesForTest,
  useAgentInstances,
} from "./use-agent-instances"

vi.mock("@/lib/api/agent-instances", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/agent-instances")>()),
  listAgentInstances: vi.fn(),
}))
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn(() => Promise.resolve(() => {})),
  onTransportReconnect: () => null,
}))

const CLAUDE: InstanceSummary = {
  id: "claude_code",
  name: "Claude Code",
  enabled: true,
}
const WORK: InstanceSummary = {
  id: "claude_code@work",
  name: "Work",
  color: "#2563eb",
  enabled: true,
  account_mode: "separate_folder",
}
const CODEX: InstanceSummary = { id: "codex", name: "Codex", enabled: true }

const listed = vi.mocked(listAgentInstances)

/** Says once the accounts are read, so a test can tell "hidden" from "not
 *  read yet". */
function Loaded() {
  const { instances } = useAgentInstances()
  return instances === null ? null : <span data-testid="loaded" />
}

function wrap(node: ReactNode) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {node}
      <Loaded />
    </NextIntlClientProvider>
  )
}

const loaded = () => screen.findByTestId("loaded")
const select = () => screen.queryByRole("combobox", { name: "Account" })

beforeEach(() => {
  resetAgentInstancesForTest()
  listed.mockResolvedValue([CLAUDE, WORK, CODEX])
})

afterEach(() => {
  cleanup()
  vi.clearAllMocks()
  resetAgentInstancesForTest()
})

describe("AgentInstanceSelect", () => {
  it("renders nothing while the agent has one account, and shows with two", async () => {
    const onChange = vi.fn()
    const { rerender } = render(
      wrap(
        <AgentInstanceSelect kind="codex" value={null} onChange={onChange} />
      )
    )
    await loaded()
    expect(select()).toBeNull()
    rerender(
      wrap(
        <AgentInstanceSelect
          kind="claude_code"
          value={null}
          onChange={onChange}
        />
      )
    )
    expect(select()).not.toBeNull()
    // The default one held: named after its agent, never `kind@slug`.
    expect(select()).toHaveTextContent("Claude Code")
    expect(document.body.textContent).not.toContain("claude_code")
  })

  it("renders nothing for no agent", async () => {
    render(
      wrap(<AgentInstanceSelect kind={null} value={null} onChange={vi.fn()} />)
    )
    await loaded()
    expect(select()).toBeNull()
  })

  it("lists each account by its name, the default one marked, and picks by id", async () => {
    const user = userEvent.setup()
    const onChange = vi.fn()
    render(
      wrap(
        <AgentInstanceSelect
          kind="claude_code"
          value="claude_code"
          onChange={onChange}
        />
      )
    )
    await loaded()
    await user.click(select()!)
    const options = await screen.findAllByRole("option")
    expect(options.map((o) => o.textContent)).toEqual([
      "Claude CodeDefault",
      "Work",
    ])
    await user.click(screen.getByRole("option", { name: "Work" }))
    expect(onChange).toHaveBeenCalledWith("claude_code@work")
  })

  it("shows a removed account as such, with the default offered to fall back to", async () => {
    const user = userEvent.setup()
    const onChange = vi.fn()
    listed.mockResolvedValue([CLAUDE, CODEX])
    render(
      wrap(
        <AgentInstanceSelect
          kind="claude_code"
          value="claude_code@gone"
          onChange={onChange}
        />
      )
    )
    await loaded()
    expect(select()).toHaveTextContent("Removed account")
    await user.click(select()!)
    const removed = await screen.findByRole("option", {
      name: "Removed account",
    })
    expect(removed).toHaveAttribute("aria-disabled", "true")
    await user.click(screen.getByRole("option", { name: /Claude Code/ }))
    // The bare kind: its default account.
    expect(onChange).toHaveBeenCalledWith("claude_code")
  })

  it("reads the accounts once for every picker, and again on focus", async () => {
    render(
      wrap(
        <>
          <AgentInstanceSelect
            kind="claude_code"
            value={null}
            onChange={vi.fn()}
          />
          <AgentInstanceSelect kind="codex" value={null} onChange={vi.fn()} />
        </>
      )
    )
    await loaded()
    expect(listed).toHaveBeenCalledTimes(1)
    expect(vi.mocked(subscribe)).toHaveBeenCalledWith(
      "app://acp-agents-updated",
      expect.any(Function)
    )
    expect(vi.mocked(subscribe)).toHaveBeenCalledWith(
      AGENT_INSTANCES_CHANGED_EVENT,
      expect.any(Function)
    )
    // An account added to Codex elsewhere.
    listed.mockResolvedValue([
      CLAUDE,
      WORK,
      CODEX,
      { id: "codex@work", name: "Codex work", enabled: true },
    ])
    act(() => {
      window.dispatchEvent(new Event("focus"))
    })
    await waitFor(() =>
      expect(screen.getAllByRole("combobox", { name: "Account" })).toHaveLength(
        2
      )
    )
    expect(listed).toHaveBeenCalledTimes(2)
  })

  it("keeps the list it has when a read fails", async () => {
    render(
      wrap(
        <AgentInstanceSelect
          kind="claude_code"
          value={null}
          onChange={vi.fn()}
        />
      )
    )
    await loaded()
    listed.mockRejectedValue(new Error("offline"))
    act(() => {
      window.dispatchEvent(new Event("focus"))
    })
    await waitFor(() => expect(listed).toHaveBeenCalledTimes(2))
    await act(async () => {})
    expect(select()).not.toBeNull()
  })

  it("renders the same under the phone UI: a select a settings row can stack", async () => {
    render(
      wrap(
        <MobileUiProvider>
          <div data-testid="control">
            <AgentInstanceSelect
              kind="claude_code"
              value="claude_code@work"
              onChange={vi.fn()}
            />
          </div>
        </MobileUiProvider>
      )
    )
    await loaded()
    expect(select()).toHaveTextContent("Work")
    // Its own trigger is the control's direct child: `SettingRow`'s phone
    // layout puts a combobox under the title at full width.
    expect(select()!.parentElement).toBe(screen.getByTestId("control"))
  })
})
