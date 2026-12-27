import { render, screen, fireEvent, within } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"
import type { AgentsAttention } from "@/components/agents/use-agents-attention"
import type { Alert } from "@/contexts/alert-context"

// Drive the list straight off the context value; the store's own behaviour
// (push / dismiss / cap) is covered by the provider.
let alerts: Alert[] = []
const store = vi.hoisted(() => ({ dismissAlert: vi.fn(), clearAll: vi.fn() }))
vi.mock("@/contexts/alert-context", () => ({
  useAlertContext: () => ({
    alerts,
    hasAlerts: alerts.length > 0,
    pushAlert: vi.fn(),
    ...store,
  }),
}))

vi.mock("@/contexts/acp-connections-context", () => ({
  useAcpActions: () => ({ connect: vi.fn() }),
}))

const attention = vi.hoisted(() => ({
  current: null as AgentsAttention | null,
}))
vi.mock("@/components/agents/use-agents-attention", () => ({
  useAgentsAttention: () => attention.current,
}))

vi.mock("@/lib/platform", () => ({ openUrl: vi.fn() }))
vi.mock("@/lib/api", () => ({ openSettingsWindow: vi.fn() }))

import { StatusBarAlerts } from "./status-bar-alerts"
import enMessages from "@/i18n/messages/en.json"
import { decorPartOf } from "@/lib/theme-decor/test-parts"

const EVIDENCE =
  "dropped 1 unreadable update(s)\n" +
  "stderr (this turn, last 1 lines):\n  Error: 401 Unauthorized"

function makeAlert(overrides: Partial<Alert>): Alert {
  return {
    id: "a1",
    level: "error",
    message: "Agent error",
    detail: "claude ended the turn without producing any response.",
    timestamp: 0,
    ...overrides,
  }
}

function openAlerts(list: Alert[]) {
  alerts = list
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <StatusBarAlerts />
    </NextIntlClientProvider>
  )
  // The trigger is the only button before the popover opens.
  fireEvent.click(screen.getByRole("button"))
}

beforeEach(() => {
  vi.clearAllMocks()
  attention.current = null
})

describe("StatusBarAlerts — evidence disclosure", () => {
  it("offers a collapsed expander for an alert carrying evidence", async () => {
    openAlerts([makeAlert({ evidence: EVIDENCE })])

    const toggle = await screen.findByRole("button", { name: "Details" })
    expect(toggle).toHaveAttribute("aria-expanded", "false")
    // Evidence is agent output — never dumped inline into the alert list.
    expect(screen.queryByText(/401 Unauthorized/)).toBeNull()
  })

  it("reveals and re-hides the evidence on toggle", async () => {
    openAlerts([makeAlert({ evidence: EVIDENCE })])

    const toggle = await screen.findByRole("button", { name: "Details" })
    fireEvent.click(toggle)
    expect(screen.getByText(/401 Unauthorized/)).toBeVisible()
    expect(toggle).toHaveAttribute("aria-expanded", "true")

    fireEvent.click(toggle)
    expect(screen.queryByText(/401 Unauthorized/)).toBeNull()
    expect(toggle).toHaveAttribute("aria-expanded", "false")
  })

  it("shows no expander when the alert carries no evidence", async () => {
    openAlerts([makeAlert({})])

    // The alert still renders; only the expander is absent, so the copy that
    // points at it is never shown for an alert with nothing behind it.
    expect(
      await screen.findByText(
        "claude ended the turn without producing any response."
      )
    ).toBeVisible()
    expect(screen.queryByRole("button", { name: "Details" })).toBeNull()
  })
})

describe("StatusBarAlerts — the notification record", () => {
  it("lists the newest first", async () => {
    openAlerts([
      makeAlert({ id: "a1", message: "older", detail: undefined }),
      makeAlert({ id: "a2", message: "newer", detail: undefined }),
    ])
    const newer = await screen.findByText("newer")
    const older = screen.getByText("older")
    expect(
      newer.compareDocumentPosition(older) & Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy()
  })

  it("runs a callback action a notification carried", async () => {
    const run = vi.fn()
    openAlerts([
      makeAlert({
        message: "Claude Code: Authentication required.",
        actions: [{ label: "Sign in", run }],
      }),
    ])
    const action = await screen.findByRole("button", { name: "Sign in" })
    expect(decorPartOf(action, "button")).toBe(action)
    fireEvent.click(action)
    expect(run).toHaveBeenCalledTimes(1)
  })
})

describe("StatusBarAlerts — agents that need attention", () => {
  const TEXT = "Some agents need attention"
  const older = makeAlert({ id: "a1", message: "older", detail: undefined })

  beforeEach(() => {
    attention.current = {
      agents: ["claude_code", "codex"],
      view: vi.fn(),
      dismiss: vi.fn(),
    }
  })

  it("lists them first, by name, and counts them", async () => {
    openAlerts([older])
    expect(screen.getByRole("button", { name: "Alerts" })).toHaveTextContent(
      "2"
    )
    const entry = await screen.findByText(TEXT)
    expect(screen.getByText("Claude Code, Codex")).toBeVisible()
    expect(
      entry.compareDocumentPosition(screen.getByText("older")) &
        Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy()
  })

  it("leads to them", async () => {
    openAlerts([])
    fireEvent.click(await screen.findByRole("button", { name: "View" }))
    expect(attention.current!.view).toHaveBeenCalledTimes(1)
  })

  it("dismisses each entry where it is kept", async () => {
    openAlerts([older])
    const [first, second] = await screen.findAllByRole("button", {
      name: "Dismiss",
    })
    fireEvent.click(first)
    expect(attention.current!.dismiss).toHaveBeenCalledTimes(1)
    expect(store.dismissAlert).not.toHaveBeenCalled()
    fireEvent.click(second)
    expect(store.dismissAlert).toHaveBeenCalledWith("a1")
    expect(attention.current!.dismiss).toHaveBeenCalledTimes(1)
  })

  it("goes with the rest when the list is cleared", async () => {
    openAlerts([older])
    await screen.findByText(TEXT)
    const [clear] = within(screen.getByRole("dialog")).getAllByRole("button")
    fireEvent.click(clear)
    expect(store.clearAll).toHaveBeenCalledTimes(1)
    expect(attention.current!.dismiss).toHaveBeenCalledTimes(1)
  })
})
