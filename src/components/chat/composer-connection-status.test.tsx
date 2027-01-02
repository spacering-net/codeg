import { act, render, screen, waitFor } from "@testing-library/react"
import { Profiler } from "react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type {
  ConnectErrorInfo,
  ConnectionState,
  ConnectPendingInfo,
} from "@/contexts/acp-connections-context"

const fake = vi.hoisted(() => {
  const state = {
    // The store entry for the tab under test. `undefined` is the real shape of
    // a disconnected composer — teardown REMOVES the entry, it doesn't park a
    // "disconnected" one.
    conn: undefined as ConnectionState | undefined,
    /** Why the last connect failed (the store's side table). */
    connectError: undefined as ConnectErrorInfo | undefined,
    /** The connect in flight (the store's side table). */
    connectPending: undefined as ConnectPendingInfo | undefined,
    reconnectInfo: null as {
      agentType: string
      workingDir: string | null
      sessionId: string | null
    } | null,
    reconnect: vi.fn(async () => true),
    /** contextKeys the component asked to reconnect, in order. */
    reconnectedKeys: [] as string[],
    /** The component's store subscriptions, to tell it the entry changed. */
    listeners: new Set<() => void>(),
  }
  return {
    state,
    // Stable across renders — the component's useCallback deps include it, and
    // `getConnection` must return a stable reference for useSyncExternalStore.
    store: {
      getConnection: () => state.conn,
      getConnectPending: () => state.connectPending,
      getConnectError: () => state.connectError,
      getActiveKey: () => null,
      subscribeKey: (_key: string, cb: () => void) => {
        state.listeners.add(cb)
        return () => state.listeners.delete(cb)
      },
      subscribeActiveKey: () => () => {},
    },
    actions: {
      reconnect: (key: string) => {
        state.reconnectedKeys.push(key)
        return state.reconnect()
      },
      getReconnectInfo: () => state.reconnectInfo,
    },
  }
})

vi.mock("@/contexts/acp-connections-context", () => ({
  useConnectionStore: () => fake.store,
  useAcpActions: () => fake.actions,
}))

// What matters here is which conversation the report is asked about.
vi.mock("@/components/settings/agent-diagnostics-dialog", () => ({
  AgentDiagnosticsDialog: ({
    open,
    agentType,
    connectionId,
  }: {
    open: boolean
    agentType?: string
    connectionId?: string
  }) =>
    open ? (
      <div role="dialog">{`${agentType} on ${connectionId ?? "nothing"}`}</div>
    ) : null,
}))

import { ComposerConnectionStatus } from "./composer-connection-status"

const copy = enMessages.Folder.statusBar.connection
const diagnose = enMessages.DiagnosticsSettings.button

/** A live, idle owner connection — only the fields this component reads. */
function connected(over: Partial<ConnectionState> = {}): ConnectionState {
  return {
    connectionId: "conn-1",
    agentType: "claude_code",
    workingDir: "/Users/dev/repo",
    sessionId: "sess-abc-123",
    status: "connected",
    error: null,
    isViewer: false,
    backgroundOutstanding: 0,
    backgroundTasks: [],
    asyncTasks: [],
    remoteControl: null,
    agentsAtWork: [],
    agentsMail: false,
    ...over,
  } as unknown as ConnectionState
}

function renderStatus(tabId: string | null = "tab-1") {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ComposerConnectionStatus tabId={tabId} />
    </NextIntlClientProvider>
  )
}

async function openPopover() {
  await userEvent.click(
    screen.getByRole("button", {
      name: new RegExp(copy.title, "i"),
    })
  )
}

/**
 * The agent label, NOT the `<title>` lucide/AgentIcon puts inside its SVG —
 * both carry the same text, so an undisambiguated query matches twice.
 */
function findAgentLabel(label: string) {
  return screen.findByText(label, { selector: "span" })
}

describe("ComposerConnectionStatus", () => {
  beforeEach(() => {
    vi.clearAllMocks()
    fake.state.conn = connected()
    fake.state.connectError = undefined
    fake.state.connectPending = undefined
    fake.state.reconnectInfo = {
      agentType: "claude_code",
      workingDir: "/Users/dev/repo",
      sessionId: "sess-abc-123",
    }
    fake.state.reconnect = vi.fn(async () => true)
    fake.state.reconnectedKeys = []
    fake.state.listeners.clear()
  })

  it("draws nothing again while only a streaming reply moves through the connection", () => {
    // The store hands out a new connection on every event of a streaming
    // reply; nothing the heart shows moves with them. Read whole, it drew the
    // heart and its popover again some forty times a second.
    let draws = 0
    // Present on every real entry, so a change to them is a change of value.
    const base = connected({
      status: "prompting",
      lastAppliedSeq: 0,
      hasPrompted: false,
    } as never)
    fake.state.conn = base
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <Profiler id="status" onRender={() => (draws += 1)}>
          <ComposerConnectionStatus tabId="tab-1" />
        </Profiler>
      </NextIntlClientProvider>
    )
    const settled = draws
    const emit = (conn: ConnectionState) =>
      act(() => {
        fake.state.conn = conn
        for (const cb of fake.state.listeners) cb()
      })
    emit({ ...base, lastAppliedSeq: 41 } as never)
    emit({ ...base, lastAppliedSeq: 42, hasPrompted: true } as never)
    expect(draws).toBe(settled)

    // What it shows still reaches it.
    emit(connected({ status: "connected" }))
    expect(draws).toBeGreaterThan(settled)
    expect(
      screen.getByRole("button", { name: `${copy.title}: ${copy.connected}` })
    ).toBeInTheDocument()
  })

  it("keeps the status readable on the trigger before anything is clicked", () => {
    renderStatus()

    expect(
      screen.getByRole("button", {
        name: `${copy.title}: ${copy.connected}`,
      })
    ).toBeInTheDocument()
    // The panel is a popover — nothing is rendered until the trigger is used.
    expect(screen.queryByText(copy.workingDir)).not.toBeInTheDocument()
  })

  it("names the agent and its live details once opened", async () => {
    renderStatus()
    await openPopover()

    expect(await findAgentLabel("Claude Code")).toBeInTheDocument()
    expect(screen.getByText("/Users/dev/repo")).toBeInTheDocument()
    expect(screen.getByText("sess-abc-123")).toBeInTheDocument()
    expect(screen.getByText(copy.connected)).toBeInTheDocument()
  })

  it("tells a responding session apart from a resting one inside the popover", async () => {
    fake.state.conn = connected({ status: "prompting" })
    renderStatus()

    // The trigger still collapses `prompting` into `connected` — the icon is a
    // connection signal, not a turn signal.
    expect(
      screen.getByRole("button", {
        name: `${copy.title}: ${copy.connected}`,
      })
    ).toBeInTheDocument()

    await openPopover()
    expect(await screen.findByText(copy.prompting)).toBeInTheDocument()
  })

  it("reconnects the live connection when the button is clicked", async () => {
    renderStatus()
    await openPopover()

    await userEvent.click(
      await screen.findByRole("button", { name: copy.reconnect })
    )

    expect(fake.state.reconnectedKeys).toEqual(["tab-1"])
  })

  it("still offers reconnect when no connection entry exists at all", async () => {
    fake.state.conn = undefined
    renderStatus()

    expect(
      screen.getByRole("button", {
        name: `${copy.title}: ${copy.disconnected}`,
      })
    ).toBeInTheDocument()

    await openPopover()
    // The remembered connect params still name the agent and its cwd, so a
    // disconnected composer isn't a blank panel.
    expect(await findAgentLabel("Claude Code")).toBeInTheDocument()
    expect(screen.getByText("/Users/dev/repo")).toBeInTheDocument()

    const button = await screen.findByRole("button", { name: copy.reconnect })
    expect(button).toBeEnabled()
    await userEvent.click(button)
    expect(fake.state.reconnectedKeys).toEqual(["tab-1"])
  })

  it("reconnects from a failed connection, surfacing the error", async () => {
    fake.state.conn = connected({
      status: "error",
      error: "spawn claude ENOENT",
    })
    renderStatus()
    await openPopover()

    expect(await screen.findByText("spawn claude ENOENT")).toBeInTheDocument()
    await userEvent.click(
      await screen.findByRole("button", { name: copy.reconnect })
    )
    expect(fake.state.reconnectedKeys).toEqual(["tab-1"])
  })

  it("reads a failed connect as an error, not as 'disconnected'", async () => {
    // A connect that failed leaves no store entry — the same shape as never
    // having connected. The side table is what tells the two apart.
    fake.state.conn = undefined
    fake.state.connectError = {
      agentType: "codex",
      title: "Codex connection failed",
      detail: "spawn codex-acp ENOENT",
      opensAgentSettings: false,
    }
    renderStatus()

    const trigger = screen.getByRole("button", {
      name: `${copy.title}: ${copy.error}`,
    })
    expect(trigger).toHaveAttribute(
      "title",
      "Codex - Codex connection failed · spawn codex-acp ENOENT"
    )

    await openPopover()
    expect(
      await screen.findByText(
        "Codex connection failed · spawn codex-acp ENOENT"
      )
    ).toBeInTheDocument()
    // Reconnect stays the way out of it.
    await userEvent.click(
      await screen.findByRole("button", { name: copy.reconnect })
    )
    expect(fake.state.reconnectedKeys).toEqual(["tab-1"])
  })

  it("reads as connecting while a dropped connection is being replaced", () => {
    fake.state.conn = connected({ status: "disconnected" })
    fake.state.connectPending = {
      agentType: "claude_code",
      workingDir: "/Users/dev/repo",
    }
    renderStatus()
    expect(
      screen.getByRole("button", { name: new RegExp(copy.connecting, "i") })
    ).toBeInTheDocument()
  })

  it("lets a live entry's own state win over a stale connect failure", () => {
    fake.state.connectError = {
      agentType: "codex",
      title: "Codex connection failed",
      detail: null,
      opensAgentSettings: false,
    }
    renderStatus()
    expect(
      screen.getByRole("button", {
        name: `${copy.title}: ${copy.connected}`,
      })
    ).toBeInTheDocument()
  })

  it("disables the button when there is no reconnect target", async () => {
    fake.state.conn = undefined
    fake.state.reconnectInfo = null
    renderStatus()
    await openPopover()

    expect(
      await screen.findByText(copy.reconnectUnavailable)
    ).toBeInTheDocument()
    expect(screen.getByRole("button", { name: copy.reconnect })).toBeDisabled()
    expect(fake.state.reconnectedKeys).toEqual([])
  })

  it("warns that reconnecting an owner mid-turn destroys the running work", async () => {
    fake.state.conn = connected({ status: "prompting" })
    renderStatus()
    await openPopover()

    expect(
      await screen.findByText(copy.reconnectInterrupts)
    ).toBeInTheDocument()
    // Still offered — the warning informs, it doesn't gate.
    expect(screen.getByRole("button", { name: copy.reconnect })).toBeEnabled()
  })

  it("warns while background work is outstanding, even between turns", async () => {
    fake.state.conn = connected({ backgroundOutstanding: 2 })
    renderStatus()
    await openPopover()

    expect(
      await screen.findByText(copy.reconnectInterrupts)
    ).toBeInTheDocument()
  })

  it("warns while an async task is running, even with nothing outstanding", async () => {
    fake.state.conn = connected({
      asyncTasks: [
        {
          task_id: "call_bg_1",
          name: "npm run dev",
          task_type: "shell",
          description: "",
          show_in_transcript: false,
          can_stop: true,
          state: "running",
        },
      ],
    })
    renderStatus()
    await openPopover()

    expect(
      await screen.findByText(copy.reconnectInterrupts)
    ).toBeInTheDocument()
  })

  it("skips the warning for a viewer, whose reconnect only re-attaches", async () => {
    fake.state.conn = connected({ status: "prompting", isViewer: true })
    renderStatus()
    await openPopover()

    expect(await screen.findByText(copy.viewerNote)).toBeInTheDocument()
    expect(screen.queryByText(copy.reconnectInterrupts)).not.toBeInTheDocument()
  })

  it("opens the report on this conversation, and keeps it there", async () => {
    renderStatus()
    await openPopover()
    await userEvent.click(await screen.findByRole("button", { name: diagnose }))

    const report = await screen.findByText("claude_code on conn-1")
    expect(screen.queryByText(copy.workingDir)).not.toBeInTheDocument()

    // A reconnect doesn't swap what the report is about.
    act(() => {
      fake.state.conn = connected({ connectionId: "conn-2" })
      for (const cb of fake.state.listeners) cb()
    })
    expect(report).toHaveTextContent("claude_code on conn-1")
  })

  it("offers the report where no connection came up", async () => {
    fake.state.conn = undefined
    fake.state.connectError = {
      agentType: "codex",
      title: "Codex connection failed",
      detail: null,
      opensAgentSettings: false,
    }
    renderStatus()
    await openPopover()
    await userEvent.click(await screen.findByRole("button", { name: diagnose }))

    expect(await screen.findByText("codex on nothing")).toBeInTheDocument()
  })

  it("shows progress and blocks a double-click while reconnecting", async () => {
    let release: (() => void) | undefined
    fake.state.reconnect = vi.fn(
      () =>
        new Promise<boolean>((resolve) => {
          release = () => resolve(true)
        })
    )
    renderStatus()
    await openPopover()

    await userEvent.click(
      await screen.findByRole("button", { name: copy.reconnect })
    )

    const busy = await screen.findByRole("button", { name: copy.reconnecting })
    expect(busy).toBeDisabled()
    await userEvent.click(busy)
    expect(fake.state.reconnect).toHaveBeenCalledTimes(1)

    release?.()
    await waitFor(() =>
      expect(screen.getByRole("button", { name: copy.reconnect })).toBeEnabled()
    )
  })
})
