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
    program: null,
    settled: null,
    problem: null,
    readiness: null,
    connection: null,
    version: "1.0.0",
    newer: null,
    busy: false,
    queued: false,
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
const OFF = row("cline", { enabled: false }, { name: "Cline" })
const MISSING = row(
  "custom:goose",
  { program: { type: "not_installed" } },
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
  it("says its version and what it runs on, and nothing of being all right", () => {
    show({ rows: [CLAUDE] })
    const claude = rowOf("claude_code")
    expect(claude.getByText("1.0.0")).toBeInTheDocument()
    expect(claude.getByText("Work")).toBeInTheDocument()
    expect(claude.getByText("+2")).toHaveAttribute(
      "title",
      "2 more connections"
    )
    expect(claude.getByText("60% left")).toBeInTheDocument()
    expect(claude.queryByText("Ready")).toBeNull()
    expect(
      claude.queryByRole("button", { name: /^(Upgrade|Sign in|Connect)/ })
    ).toBeNull()
  })

  it("offers a newer version under the one there is", async () => {
    const old = { ...CLAUDE, newer: "2.2.0" }
    show({ rows: [old, { ...CODEX, newer: "3.0.0", enabled: false }] })
    const user = userEvent.setup()
    await user.click(
      screen.getByRole("button", { name: "Upgrade to 2.2.0: Claude Code" })
    )
    expect(calls.onAct).toHaveBeenCalledWith(old, "update")
    expect(calls.onOpen).not.toHaveBeenCalled()

    // One that is off can wait.
    await user.click(screen.getByRole("button", { name: "Not in use (1)" }))
    expect(rowOf("codex").queryByText(/3\.0\.0/)).toBeNull()
  })

  it("says what is wrong with the program beside its version", async () => {
    const tooOld = row("codex", {
      program: { type: "too_old" },
      newer: "2.0.0",
    })
    const failed = row("gemini", {
      program: { type: "broken", why: "install_failed" },
      version: null,
    })
    show({ rows: [tooOld, failed] })
    const codex = rowOf("codex")
    expect(codex.getByText("1.0.0")).toBeInTheDocument()
    expect(codex.getByText("Version too old")).toBeInTheDocument()
    // The problem comes first, and has the button.
    expect(codex.queryByText("Upgrade to 2.0.0")).toBeNull()
    const user = userEvent.setup()
    await user.click(codex.getByRole("button", { name: "Upgrade: codex" }))
    expect(calls.onAct).toHaveBeenLastCalledWith(tooOld, "update")

    expect(rowOf("gemini").getByText("Install failed")).toBeInTheDocument()
    await user.click(screen.getByRole("button", { name: "Retry: gemini" }))
    expect(calls.onAct).toHaveBeenLastCalledWith(failed, "retry")
  })

  it("says why there is nothing to run on where the connection is", async () => {
    const none = row("codex", { problem: { type: "not_set_up" } })
    const out = row("claude_code", {
      problem: { type: "used_up" },
      connection: { name: "API", left: null, metered: true, others: 0 },
    })
    show({ rows: [none, out] })
    expect(rowOf("codex").getByText("Not connected")).toBeInTheDocument()
    const user = userEvent.setup()
    await user.click(screen.getByRole("button", { name: "Connect: codex" }))
    expect(calls.onAct).toHaveBeenCalledWith(none, "connect")
    expect(calls.onOpen).not.toHaveBeenCalled()

    const claude = rowOf("claude_code")
    expect(claude.getByText("API")).toBeInTheDocument()
    expect(claude.getByText("Used up")).toBeInTheDocument()
    expect(claude.queryByText("Pay as you go")).toBeNull()
  })

  it("leads from its connection to the agent's connections", async () => {
    show()
    const user = userEvent.setup()
    await user.click(screen.getByRole("button", { name: "Work: Claude Code" }))
    expect(calls.onOpen).toHaveBeenCalledTimes(1)
    expect(calls.onOpen).toHaveBeenCalledWith("claude_code", "sources")
  })

  it("says how far an install is, and stops it", async () => {
    const installing = row("codex", {
      program: {
        type: "installing",
        install: { type: "installing", progress: 40, cancellable: true },
      },
      busy: true,
    })
    show({ rows: [installing] })
    expect(rowOf("codex").getByText(/40/)).toBeInTheDocument()
    const user = userEvent.setup()
    await user.click(
      screen.getByRole("button", { name: "Cancel install: codex" })
    )
    expect(calls.onAct).toHaveBeenCalledWith(installing, "cancel_install")
  })

  it("keeps the version while it becomes another one", () => {
    const install = { type: "installing", upgrading: true } as const
    show({
      rows: [
        row("codex", {
          program: { type: "installing", install },
          newer: "2.0.0",
        }),
        row("gemini", { newer: "3.0.0", queued: true }),
        row("grok", { newer: "4.0.0" }),
      ],
    })
    expect(rowOf("codex").getByText("1.0.0")).toBeInTheDocument()
    expect(rowOf("codex").getByText("Upgrading to 2.0.0…")).toBeInTheDocument()
    expect(rowOf("gemini").getByText("Waiting to upgrade")).toBeInTheDocument()
    expect(rowOf("gemini").queryByText(/3\.0\.0/)).toBeNull()
    // The words are under the version, whatever is beside them.
    for (const line of [
      rowOf("codex").getByText("Upgrading to 2.0.0…"),
      rowOf("grok").getByText("Upgrade to 4.0.0"),
    ]) {
      expect(line.previousSibling).toBeNull()
      expect(line.nextSibling).not.toBeNull()
    }
    // It can join them.
    expect(
      screen.getByRole("button", { name: "Upgrade to 4.0.0: grok" })
    ).toBeEnabled()
  })

  it("marks an agent the user added", () => {
    show({ rows: [row("custom:goose", {}, { name: "Goose" })] })
    expect(rowOf("custom:goose").getByText("Custom")).toBeInTheDocument()
  })

  it("holds its buttons back while it is looked at", () => {
    show({
      rows: [
        row("codex", { newer: "2.0.0", busy: true }),
        row("gemini", { problem: { type: "sign_in_needed" }, busy: true }),
      ],
    })
    expect(
      screen.getByRole("button", { name: "Upgrade to 2.0.0: codex" })
    ).toBeDisabled()
    expect(
      screen.getByRole("button", { name: "Sign in: gemini" })
    ).toBeDisabled()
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
    // One that isn't there can be turned off: it is offered while it is on.
    await user.click(screen.getByRole("switch", { name: "Turn on Goose" }))
    expect(calls.onEnable).toHaveBeenCalledWith(MISSING, false)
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
