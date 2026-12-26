import { act, fireEvent, render, screen, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { Settings2 } from "lucide-react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { AcpAgentInfo, AgentType } from "@/lib/types"

import { AgentList, type AgentListProps } from "./agent-list"
import type { AgentRow } from "./agent-row"
import { agentInfo } from "./test-fixtures"
import { drag } from "./test-motion"

vi.mock("motion/react", async (orig) => ({
  ...(await orig<typeof import("motion/react")>()),
  ...(await import("./test-motion")).motionStandIn,
}))

function row(
  agent_type: AgentType,
  more: Partial<AgentRow> = {},
  agent: Partial<AcpAgentInfo> = {}
): AgentRow {
  return {
    agent: agentInfo({ agent_type, ...agent }),
    enabled: true,
    state: { type: "ready" },
    readiness: null,
    connection: null,
    running: 0,
    version: "1.0.0",
    newer: null,
    action: null,
    busy: false,
    ...more,
  }
}

const CLAUDE = row(
  "claude_code",
  { connection: { name: "Work", left: 60, metered: false, others: 2 } },
  { name: "Claude Code" }
)
const CODEX = row("codex", {}, { name: "Codex" })
const GEMINI = row("gemini", {}, { name: "Gemini CLI" })
const OFF = row(
  "cline",
  { enabled: false, state: { type: "off" } },
  { name: "Cline" }
)
const MISSING = row(
  "custom:goose",
  { state: { type: "not_installed" }, version: null, action: "install" },
  { name: "Goose" }
)

const calls = {
  onOpen: vi.fn(),
  onAct: vi.fn(),
  onEnable: vi.fn(),
  onOrder: vi.fn(),
}

function list(props: Partial<AgentListProps>) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <AgentList
        rows={[CLAUDE, CODEX, GEMINI]}
        selected={null}
        menuOf={() => []}
        {...calls}
        {...props}
      />
    </NextIntlClientProvider>
  )
}

const show = (props: Partial<AgentListProps> = {}) => render(list(props))

const rowOf = (agentType: AgentType) =>
  within(
    document.querySelector<HTMLElement>(`[data-agent-type="${agentType}"]`)!
  )

const order = () =>
  within(screen.getByRole("list", { name: "Agents in use" }))
    .getAllByRole("listitem")
    .map((item) => item.getAttribute("data-agent-type"))

beforeEach(() => vi.clearAllMocks())

describe("a row", () => {
  it("says how the agent stands and what it runs on", () => {
    show({
      rows: [
        { ...CLAUDE, running: 1, version: "2.1.0", newer: "2.2.0" },
        row("codex", {
          state: { type: "used_up" },
          connection: { name: "API", left: null, metered: true, others: 0 },
        }),
      ],
    })
    // On one line for a narrow list and in columns for a wide one: a style
    // sheet hides one of them.
    const claude = rowOf("claude_code")
    expect(claude.getAllByText("Ready")).toHaveLength(2)
    expect(claude.getByText("Work · 60% left")).toBeInTheDocument()
    expect(claude.getByText("Work")).toBeInTheDocument()
    expect(claude.getByText("+2")).toHaveAttribute(
      "title",
      "2 more connections"
    )
    expect(claude.getByText("60% left")).toBeInTheDocument()
    expect(claude.getByText("1 conversation running")).toBeInTheDocument()
    expect(claude.getByText("2.1.0 · 2.2.0 available")).toBeInTheDocument()

    const codex = rowOf("codex")
    expect(codex.getAllByText("Used up")).toHaveLength(2)
    expect(codex.getByText("API · Pay as you go")).toBeInTheDocument()
    expect(codex.getByText("Pay as you go")).toBeInTheDocument()
  })

  it("says how far an install is", () => {
    show({
      rows: [
        row("codex", {
          state: {
            type: "installing",
            install: { type: "installing", progress: 40 },
          },
        }),
      ],
    })
    expect(rowOf("codex").getAllByText(/40/)).toHaveLength(2)
  })

  it("marks an agent the user added", () => {
    show({ rows: [row("custom:goose", {}, { name: "Goose" })] })
    expect(rowOf("custom:goose").getByText("Custom")).toBeInTheDocument()
  })

  it("has one button at most, which doesn't open the settings", async () => {
    const signedOut = row("codex", {
      state: { type: "sign_in_needed" },
      action: "sign_in",
    })
    show({ rows: [CLAUDE, signedOut] })
    expect(
      rowOf("claude_code").queryByRole("button", { name: /^(Sign in|Update)/ })
    ).toBeNull()

    const user = userEvent.setup()
    await user.click(
      rowOf("codex").getByRole("button", { name: "Sign in: codex" })
    )
    expect(calls.onAct).toHaveBeenCalledWith(signedOut, "sign_in")
    expect(calls.onOpen).not.toHaveBeenCalled()
  })

  it("holds its button back while it is looked at, but not a cancel", () => {
    show({
      rows: [
        row("codex", { action: "update", busy: true }),
        row("gemini", { action: "cancel_install", busy: true }),
      ],
    })
    expect(
      rowOf("codex").getByRole("button", { name: "Update: codex" })
    ).toBeDisabled()
    expect(
      rowOf("gemini").getByRole("button", { name: "Cancel install: gemini" })
    ).toBeEnabled()
  })

  it("opens the settings, and is switched without that", async () => {
    show({ selected: "codex" })
    const user = userEvent.setup()
    await user.click(screen.getByRole("switch", { name: "Turn on Codex" }))
    expect(calls.onEnable).toHaveBeenCalledWith(CODEX, false)
    expect(calls.onOpen).not.toHaveBeenCalled()

    const name = screen.getByRole("button", { name: "Codex" })
    expect(name).toHaveAttribute("aria-expanded", "true")
    await user.click(name)
    expect(calls.onOpen).toHaveBeenCalledWith("codex")
  })

  it("has the same menu under its button and on a right click", async () => {
    const onSelect = vi.fn()
    show({
      menuOf: () => [
        { id: "settings", label: "Settings", icon: Settings2, onSelect },
      ],
    })
    const user = userEvent.setup()
    await user.click(screen.getByRole("button", { name: "More for Codex" }))
    await user.click(await screen.findByRole("menuitem", { name: "Settings" }))
    expect(onSelect).toHaveBeenCalledTimes(1)

    fireEvent.contextMenu(screen.getByRole("button", { name: "Codex" }))
    await user.click(await screen.findByRole("menuitem", { name: "Settings" }))
    expect(onSelect).toHaveBeenCalledTimes(2)
  })
})

describe("the order", () => {
  it("is stored where a drag ends, not on the way", () => {
    show()
    act(() => drag.reorder?.(["gemini", "claude_code", "codex"]))
    expect(order()).toEqual(["gemini", "claude_code", "codex"])
    expect(calls.onOrder).not.toHaveBeenCalled()
    act(() => drag.drop?.())
    expect(calls.onOrder).toHaveBeenCalledWith([
      "gemini",
      "claude_code",
      "codex",
    ])
  })

  it("is changed with the arrow keys on a row's handle", () => {
    show()
    const handle = (name: string) =>
      screen.getByRole("button", { name: `Drag to reorder ${name}` })
    fireEvent.keyDown(handle("Codex"), { key: "ArrowUp" })
    expect(calls.onOrder).toHaveBeenLastCalledWith([
      "codex",
      "claude_code",
      "gemini",
    ])
    calls.onOrder.mockClear()
    fireEvent.keyDown(handle("Gemini CLI"), { key: "ArrowDown" })
    expect(calls.onOrder).not.toHaveBeenCalled()
  })

  it("has no handle with a single agent in use", () => {
    show({ rows: [CLAUDE, OFF] })
    expect(
      screen.queryByRole("button", { name: /^Drag to reorder/ })
    ).toBeNull()
  })
})

describe("the agents not in use", () => {
  it("are folded away under the others", async () => {
    show({ rows: [OFF, CLAUDE, MISSING] })
    expect(order()).toEqual(["claude_code"])
    expect(screen.queryByRole("button", { name: "Cline" })).toBeNull()

    const user = userEvent.setup()
    await user.click(screen.getByRole("button", { name: "Not in use (2)" }))
    expect(screen.getByRole("button", { name: "Cline" })).toBeInTheDocument()
    // One that isn't there can't be turned on; it is installed first.
    expect(screen.queryByRole("switch", { name: "Turn on Goose" })).toBeNull()
    await user.click(screen.getByRole("button", { name: "Install: Goose" }))
    expect(calls.onAct).toHaveBeenCalledWith(MISSING, "install")
  })

  it("are unfolded when one of them is open, or there are no others", () => {
    const { unmount } = show({ rows: [CLAUDE, OFF], selected: "cline" })
    expect(screen.getByRole("button", { name: "Cline" })).toBeInTheDocument()
    unmount()
    show({ rows: [OFF, MISSING] })
    expect(screen.getByRole("button", { name: "Cline" })).toBeInTheDocument()
  })
})

describe("the open agent's row", () => {
  it("is brought into view when it opens, and the list left alone otherwise", () => {
    const scroll = vi
      .spyOn(Element.prototype, "scrollIntoView")
      .mockImplementation(() => {})
    const view = show()
    expect(scroll).not.toHaveBeenCalled()

    view.rerender(list({ selected: "gemini" }))
    expect(scroll).toHaveBeenCalledTimes(1)
    expect(scroll.mock.contexts[0]).toHaveAttribute("data-agent-type", "gemini")

    // While the rows are dragged, and when they are read again.
    act(() => drag.reorder?.(["gemini", "claude_code", "codex"]))
    view.rerender(
      list({ rows: [CLAUDE, CODEX, { ...GEMINI }], selected: "gemini" })
    )
    expect(scroll).toHaveBeenCalledTimes(1)
    scroll.mockRestore()
  })
})
