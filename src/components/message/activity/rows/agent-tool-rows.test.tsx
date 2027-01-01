import { fireEvent, render, screen, within } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { SessionViewerHostContext } from "@/components/message/session-viewer-host-context"
import { TurnAgentProvider } from "@/components/message/turn-agent-context"
import enMessages from "@/i18n/messages/en.json"
import type { AgentRequest } from "@/lib/agent-contract"
import type { AdaptedToolCallPart } from "@/lib/adapters/ai-elements-adapter"
import type {
  CollabAgent,
  CollabMessage,
  CollabRun,
  CollabTree,
} from "@/lib/collab"
import {
  collabAgentFixture,
  collabTreeFixture,
} from "@/lib/collab-test-fixtures"
import { rememberAgentOptions } from "@/lib/known-agent-options"
import { ContentPartsRenderer } from "../../content-parts-renderer"
import { resetDisclosureStore } from "../disclosure-store"

const h = vi.hoisted(() => ({
  tree: null as CollabTree | null,
  requests: [] as AgentRequest[],
  pausedUntil: null as string | null,
  stop: vi.fn(async () => {}),
}))

vi.mock("@/hooks/use-collab-tree", () => ({
  useCollabSelect: (
    _id: number,
    select: (tree: CollabTree | null) => unknown
  ) => select(h.tree),
}))
vi.mock("@/hooks/use-paused-until", () => ({
  usePausedUntil: () => h.pausedUntil,
}))
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  stopCollabAgent: h.stop,
}))
const NO_REQUESTS: AgentRequest[] = []
vi.mock("@/components/chat/connection-blocking-prompts", () => ({
  useOpenRequests: (id: number | null) => (id === 7 ? h.requests : NO_REQUESTS),
  ConnectionBlockingPrompts: ({ connectionId }: { connectionId: string }) => (
    <div data-testid="prompts" data-connection={connectionId} />
  ),
}))

const PERMISSION: AgentRequest = {
  request_id: "req-1",
  response_route: "live",
  type: "approval",
  subject: "tool",
  title: "Run bash",
  options: [],
}

const open = vi.fn()

function draw(parts: AdaptedToolCallPart[]) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <SessionViewerHostContext.Provider value={{ open }}>
        <TurnAgentProvider value={{ agentType: "codex", conversationId: 1 }}>
          <ContentPartsRenderer parts={parts} role="assistant" />
        </TurnAgentProvider>
      </SessionViewerHostContext.Provider>
    </NextIntlClientProvider>
  )
}

const rows = () => [
  ...document.querySelectorAll<HTMLElement>("li[data-step-key]"),
]
const row = () => rows()[0]!

function call(
  tool: string,
  input: unknown,
  over: Partial<AdaptedToolCallPart> = {}
): AdaptedToolCallPart {
  return {
    type: "tool-call",
    toolCallId: `call-${tool}`,
    toolName: `mcp__codeg-mcp__${tool}`,
    input: JSON.stringify(input),
    state: "output-available",
    output: null,
    ...over,
  }
}

const START = call(
  "start_agent",
  { name: "tests", agent_type: "codex", task: "Fix the failing tests" },
  { output: '{"name":"tests","status":"started","run_id":"r1"}' }
)
const TELL = call(
  "tell_agent",
  { name: "tests", message: "Also the docs" },
  { output: '{"name":"tests","status":"accepted","message_id":2}' }
)

function run(over: Partial<CollabRun> = {}): CollabRun {
  return {
    id: "r1",
    conversation_id: 7,
    state: "running",
    request: "Fix the failing tests",
    steps: 0,
    reply: null,
    error: null,
    stopped_by: null,
    denied: [],
    created_at: "2026-12-31T08:00:00Z",
    ended_at: null,
    ...over,
  }
}

function message(over: Partial<CollabMessage> = {}): CollabMessage {
  return {
    id: 1,
    from_id: 1,
    to_id: 7,
    kind: "task",
    run_id: "r1",
    state: "delivered",
    dropped: null,
    channel: "turn",
    delivery_id: null,
    ...over,
  }
}

function given(
  agent: Partial<CollabAgent>,
  runs: CollabRun[] = [run()],
  messages: CollabMessage[] = [message()]
) {
  h.tree = collabTreeFixture([collabAgentFixture({ run_id: "r1", ...agent })], {
    runs,
    messages,
  })
}

const DONE = run({
  state: "completed",
  reply: "All **green** now.\n\nTwo tests were wrong.",
  ended_at: "2026-12-31T08:01:34Z",
})

beforeEach(() => {
  resetDisclosureStore()
  h.tree = null
  h.requests = NO_REQUESTS
  h.pausedUntil = null
  h.stop.mockClear()
  open.mockClear()
})

describe("start_agent", () => {
  it("says who it is, what it was started for and how it stands", () => {
    given({ status: "running" })
    draw([START])
    expect(row()).toHaveTextContent("tests")
    expect(row()).toHaveTextContent("Codex")
    expect(row()).toHaveTextContent("Fix the failing tests")
    expect(within(row()).getByText("running")).toBeInTheDocument()
    expect(row()).toHaveAttribute("data-status", "running")
  })

  it("begins with the agent, then its name, title, picks and steps", () => {
    given({ status: "completed", options: "model=gpt-6.3-astra&effort=high" }, [
      { ...DONE, steps: 12 },
    ])
    const input = { ...JSON.parse(START.input!), title: "Get them green" }
    draw([{ ...START, input: JSON.stringify(input) }])
    expect(row()).toHaveTextContent(
      "Codex·tests·Get them green·gpt-6.3-astra · high · 12 stepsFix the failing tests"
    )
  })

  it("calls what was picked by the names its last session gave", () => {
    const select = (id: string, category: string, value: string) => ({
      id,
      name: id,
      category,
      kind: {
        type: "select" as const,
        current_value: value,
        options: [{ value, name: value.toUpperCase() }],
        groups: [],
      },
    })
    rememberAgentOptions(
      "codex",
      "codex",
      {
        modes: [],
        options: [
          select("model", "model", "astra"),
          select("reasoning_effort", "thought_level", "high"),
        ],
      },
      { folder: null, values: { mode: null, options: {} } }
    )
    given({ status: "running", options: "model=astra&effort=high" })
    draw([START])
    expect(row()).toHaveTextContent("Codex·tests·ASTRA · HIGH")
  })

  it("leaves out what it wasn't given", () => {
    given({ status: "running" })
    draw([START])
    expect(row()).toHaveTextContent("Codex·testsFix the failing tests")
  })

  it("leads into its conversation, and stops it", () => {
    given({ status: "running" })
    draw([START])
    fireEvent.click(screen.getByRole("button", { name: /Open conversation/ }))
    expect(open).toHaveBeenCalledExactlyOnceWith({
      kind: "collab",
      conversationId: 7,
    })
    fireEvent.click(screen.getByRole("button", { name: "Stop tests" }))
    expect(h.stop).toHaveBeenCalledExactlyOnceWith(7)
  })

  it("begins its report under the line, and holds all of it in the panel", () => {
    given({ status: "completed" }, [DONE])
    draw([START])
    expect(row()).toHaveTextContent("done · 1m 34s")
    expect(within(row()).getByText("All green now.")).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Stop tests" })).toBeNull()

    const toggle = row().querySelector<HTMLElement>(":scope > button")!
    const before = toggle.textContent
    fireEvent.click(toggle)
    expect(screen.getByText("Two tests were wrong.")).toBeInTheDocument()
    // Opened, the line says what it said.
    expect(toggle.textContent).toBe(before)
  })

  it("keeps what came of its own work when the agent went on to more", () => {
    given({ status: "running", run_id: "r2" }, [DONE, run({ id: "r2" })])
    draw([START])
    expect(within(row()).getByText(/^done/)).toBeInTheDocument()
  })

  it("has what the agent waits for answered on it", () => {
    given({ status: "running" })
    h.requests = [PERMISSION]
    draw([START])
    expect(within(row()).getByText("waiting for you")).toBeInTheDocument()
    expect(row()).toHaveAttribute("data-status", "awaiting")
    expect(within(row()).getByTestId("prompts")).toHaveAttribute(
      "data-connection",
      "conn-7"
    )
  })

  it("has it answered here too when another agent set it on more", () => {
    given({ status: "running", run_id: "r2" }, [DONE, run({ id: "r2" })])
    h.requests = [PERMISSION]
    draw([START])
    expect(within(row()).getByTestId("prompts")).toBeInTheDocument()
    expect(within(row()).getByText("waiting for you")).toBeInTheDocument()
  })

  it("has no stop, nor a wait, of work that isn't its own", () => {
    h.pausedUntil = "2026-12-31T10:00:00Z"
    given({ status: "waiting_for_limit", run_id: "r2" }, [
      DONE,
      run({ id: "r2" }),
    ])
    draw([START])
    expect(within(row()).getByText("done · 1m 34s")).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Stop tests" })).toBeNull()
  })

  it("says why it was refused, and nothing of whoever has the name", () => {
    given({ status: "running" })
    const why = "There is an agent `tests` already (running)."
    draw([{ ...START, output: null, state: "output-error", errorText: why }])
    expect(row()).toHaveAttribute("data-status", "failed")
    expect(row()).toHaveTextContent("There is an agent tests already")
    expect(
      screen.queryByRole("button", { name: /Open conversation/ })
    ).toBeNull()
  })
})

describe("a start_agent that came to nothing without a word", () => {
  it.each(["failed" as const, "cancelled" as const])(
    "stays %s, and has nothing of whoever has the name",
    (itemStatus) => {
      given({ status: "running" })
      h.requests = [PERMISSION]
      draw([{ ...START, output: null, state: "output-error", itemStatus }])
      expect(row()).toHaveAttribute("data-status", itemStatus)
      expect(screen.queryByTestId("prompts")).toBeNull()
      expect(screen.queryByRole("button", { name: "Stop tests" })).toBeNull()
      expect(
        screen.queryByRole("button", { name: /Open conversation/ })
      ).toBeNull()
    }
  )
})

describe("tell_agent", () => {
  const told = message({ id: 2, kind: "message", run_id: "r2" })

  it("says a message hasn't arrived, or never will", () => {
    given({}, [run()], [message(), { ...told, state: "pending", run_id: null }])
    const { unmount } = draw([TELL])
    expect(row()).toHaveTextContent("Told")
    expect(row()).toHaveTextContent("Also the docs")
    expect(within(row()).getByText("on its way")).toBeInTheDocument()
    unmount()

    const lost = { state: "dropped", dropped: "not_delivered" } as const
    given({}, [run()], [message(), { ...told, ...lost, run_id: null }])
    draw([TELL])
    expect(within(row()).getByText("not delivered")).toBeInTheDocument()
  })

  it("follows what came of it", () => {
    given(
      { status: "running", run_id: "r2" },
      [DONE, run({ id: "r2" })],
      [message(), told]
    )
    h.requests = [PERMISSION]
    draw([START, TELL])
    const [started, tell] = rows()
    expect(within(tell).getByText("waiting for you")).toBeInTheDocument()
    // Only the row with the last word has the decision.
    expect(within(tell).getByTestId("prompts")).toBeInTheDocument()
    expect(within(started).queryByTestId("prompts")).toBeNull()
  })

  it("shows nothing of the parent's work on a word to it", () => {
    // Read in an agent's own conversation, whose parent is an agent too.
    given(
      { status: "running", parent_id: 9 },
      [run()],
      [message({ id: 9, from_id: 1, kind: "message" })]
    )
    h.requests = [PERMISSION]
    const output = '{"name":"parent","status":"delivered","message_id":9}'
    draw([call("tell_agent", { name: "parent", message: "Port?" }, { output })])
    expect(within(row()).getByText("delivered")).toBeInTheDocument()
    expect(screen.queryByTestId("prompts")).toBeNull()
    expect(within(row()).queryAllByRole("button")).toHaveLength(0)
  })

  it("says only that a word to the parent arrived", () => {
    const output = '{"name":"parent","status":"delivered","message_id":9}'
    draw([call("tell_agent", { name: "parent", message: "Port?" }, { output })])
    expect(row()).toHaveTextContent("Main conversation")
    expect(within(row()).getByText("delivered")).toBeInTheDocument()
  })
})

describe("list_agents and stop_agent", () => {
  it("counts the agents, and lists how each stood", () => {
    const output = JSON.stringify({
      agents: [
        { name: "ui", status: "waiting_for_limit", status_for: "4m" },
        { name: "docs", status: "completed", task: "Write them" },
        { name: "qa", status: "completed", title: "Try it all" },
      ],
    })
    draw([call("list_agents", {}, { output })])
    expect(row()).toHaveTextContent("3 agents")
    fireEvent.click(row().querySelector(":scope > button")!)
    expect(row()).toHaveTextContent("waiting for usage limit · 4m")
    expect(row()).toHaveTextContent("Write them")
    expect(row()).toHaveTextContent("Try it all")
  })

  it("names the one it stopped", () => {
    const output = '{"name":"ui","status":"idle"}'
    draw([call("stop_agent", { name: "ui" }, { output })])
    expect(row()).toHaveTextContent("Stopped ui")
    expect(row()).toHaveTextContent("was idle")
  })

  it("draws another agent's tool of the name as any other call", () => {
    draw([
      call(
        "stop_agent",
        { id: "a1" },
        { toolName: "stop_agent", canonical: "other" }
      ),
    ])
    expect(row()).not.toHaveTextContent("Stopped")
  })
})
