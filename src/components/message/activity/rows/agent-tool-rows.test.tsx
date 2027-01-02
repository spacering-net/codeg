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
import type { DbConversationSummary } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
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
  { title: "tests", agent_type: "codex", task: "Fix the failing tests" },
  { output: '{"session_id":7,"message":"Starting. Its report will wake you."}' }
)
const tell = (session_id: number, message: string, answer: object) =>
  call(
    "tell_agent",
    { session_id, message },
    { output: JSON.stringify({ session_id, ...answer }) }
  )
const TELL = tell(7, "Also the docs", {
  message_id: 2,
  message: "On its way. When it is done, its report is sent to you.",
})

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
  it("says what it was started for and how it stands", () => {
    given({ status: "running" })
    draw([START])
    // Which agent it is, its logo says; all it was asked, its panel.
    expect(row()).toHaveTextContent("tests")
    expect(row()).not.toHaveTextContent("Fix the failing tests")
    expect(within(row()).getByText("running")).toBeInTheDocument()
    expect(row()).toHaveAttribute("data-status", "running")
    fireEvent.click(row().querySelector(":scope > button")!)
    expect(row()).toHaveTextContent("Fix the failing tests")
  })

  it("has its title now, what was picked and its steps on the line", () => {
    given(
      {
        title: "Get them green",
        status: "completed",
        options: "model=gpt-6.3-astra&effort=high",
      },
      [{ ...DONE, steps: 12 }]
    )
    draw([START])
    expect(row()).toHaveTextContent(
      "Get them green·gpt-6.3-astra · high · 12 steps"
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
    expect(row()).toHaveTextContent("tests·ASTRA · HIGH")
  })

  it("goes by its task without a title", () => {
    given({ title: "", status: "running", task: "Fix **them**\n\nAll." })
    const input = { agent_type: "codex", task: "Fix **them**\n\nAll." }
    draw([{ ...START, input: JSON.stringify(input) }])
    expect(row()).toHaveTextContent(/Fix them(?!.*All)/)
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

  it("says why it was refused, and nothing of one started for the same", () => {
    given({ status: "running" })
    const why = "There are 8 agents at work already."
    draw([{ ...START, output: null, state: "output-error", errorText: why }])
    expect(row()).toHaveAttribute("data-status", "failed")
    expect(row()).toHaveTextContent(why)
    expect(
      screen.queryByRole("button", { name: /Open conversation/ })
    ).toBeNull()
  })
})

describe("a start_agent that came to nothing without a word", () => {
  it.each(["failed" as const, "cancelled" as const])(
    "stays %s, and has nothing of one started for the same",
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
    h.tree = collabTreeFixture(
      [
        collabAgentFixture({ run_id: "r1", title: "Plan", parent_id: 9 }),
        collabAgentFixture({ conversation_id: 1, parent_id: 7 }),
      ],
      { runs: [run()], messages: [message({ id: 9, kind: "message" })] }
    )
    h.requests = [PERMISSION]
    draw([tell(7, "Port?", { message_id: 9, message: "Delivered." })])
    expect(row()).toHaveTextContent("ToldPlanPort?")
    expect(within(row()).getByText("delivered")).toBeInTheDocument()
    expect(screen.queryByTestId("prompts")).toBeNull()
    expect(within(row()).queryAllByRole("button")).toHaveLength(0)
  })

  it.each([
    ["Delivered. If it answers, its message will wake you.", "delivered", null],
    [
      "Queued: it waits for the user. Do not wait for it.",
      "on its way",
      "it waits for the user",
    ],
    [
      "Not delivered: the user stopped it.",
      "not delivered",
      "the user stopped it",
    ],
    ["It is not known whether it arrived.", "may not have arrived", null],
  ])(
    "goes by the answer for a session of another tree: %s",
    (said, word, why) => {
      draw([tell(150, "It moved.", { message: said })])
      expect(row()).toHaveTextContent("ToldConversation #150It moved.")
      expect(within(row()).getByText(word)).toBeInTheDocument()
      if (why) expect(within(row()).getByText(why)).toBeInTheDocument()
      else expect(row()).not.toHaveTextContent(said.split(". ")[0])
    }
  )

  it("calls such a session what the workspace does", () => {
    useAppWorkspaceStore.setState({
      conversations: [
        { id: 150, title: "Home page", agent_type: "codex" },
      ] as DbConversationSummary[],
    })
    draw([tell(150, "It moved.", { message: "Delivered." })])
    expect(row()).toHaveTextContent("ToldHome pageIt moved.")
    useAppWorkspaceStore.setState({ conversations: [] })
  })
})

describe("list_agents and stop_agent", () => {
  const list = (output: string) => call("list_agents", {}, { output })

  it("counts the sessions, and lists each group as it stood", () => {
    draw([
      list(
        [
          "You are session 1, in /work.",
          "",
          "Agents you started:",
          "  7 · Login API · codex · running for 23m, quiet for 18m",
          "      last asked: The expiry too",
          "",
          "Other sessions at work:",
          "  150 · Home page · claude_code · running for 5m",
        ].join("\n")
      ),
    ])
    expect(row()).toHaveTextContent("2 agents")
    expect(row()).not.toHaveTextContent("Login API")
    fireEvent.click(row().querySelector(":scope > button")!)
    expect(row()).toHaveTextContent(
      "Started by this conversation7Login APICodexrunning for 23m, quiet for 18m" +
        "last asked: The expiry too"
    )
    expect(row()).toHaveTextContent(
      "Other conversations at work150Home pageClaude Coderunning for 5m"
    )
  })

  it("shows the words of a list it can't read", () => {
    draw([list("You are session 1.\nA later version's list")])
    expect(row()).toHaveAttribute("data-status", "succeeded")
    fireEvent.click(row().querySelector(":scope > button")!)
    expect(row()).toHaveTextContent("A later version's list")
  })

  it("names the one it stopped, or that had nothing to stop", () => {
    given({ title: "Login API" })
    const stop = (message: string) =>
      call(
        "stop_agent",
        { session_id: 7 },
        { output: JSON.stringify({ session_id: 7, message }) }
      )
    const { unmount } = draw([stop("Stopped. It sends no report.")])
    expect(row()).toHaveTextContent("Stopped Login API")
    expect(row()).not.toHaveTextContent("was idle")
    unmount()
    draw([stop("It had already finished.")])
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
