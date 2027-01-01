import { describe, expect, it } from "vitest"

import type { AdaptedToolCallPart } from "@/lib/adapters/ai-elements-adapter"
import {
  agentOfCall,
  agentToolCall,
  runOfCall,
  speakingMessage,
} from "@/lib/agent-tools"
import type { CollabMessage, CollabRun } from "@/lib/collab"
import {
  collabAgentFixture,
  collabTreeFixture,
} from "@/lib/collab-test-fixtures"
import { startedAgentSource } from "@/lib/sub-agent-source"

function call(
  tool: string,
  input: unknown,
  over: Partial<AdaptedToolCallPart> = {}
): AdaptedToolCallPart {
  return {
    type: "tool-call",
    toolCallId: "c1",
    toolName: `mcp__codeg-mcp__${tool}`,
    input: JSON.stringify(input),
    state: "output-available",
    output: null,
    ...over,
  }
}

const START = { name: "tests", agent_type: "codex@work", task: "Fix them" }
const STARTED = '{"name":"tests","status":"started","run_id":"r1","note":"…"}'

describe("agentToolCall", () => {
  it.each([
    ["the bare text", STARTED],
    [
      "an MCP result",
      JSON.stringify({ content: [{ type: "text", text: STARTED }] }),
    ],
    [
      "a host's envelope",
      JSON.stringify({
        result: { content: [{ type: "text", text: STARTED }] },
        error: null,
      }),
    ],
    ["Codex's record", `Wall time: 0.1 seconds\nOutput:\n${STARTED}`],
  ])("reads what start_agent answered from %s", (_, output) => {
    expect(agentToolCall(call("start_agent", START, { output }))).toMatchObject(
      {
        tool: "start_agent",
        name: "tests",
        agentType: "codex",
        task: "Fix them",
        runId: "r1",
        status: "started",
        error: null,
      }
    )
  })

  it("reads its arguments out of the envelopes hosts put around them", () => {
    const wrapped = { name: "start_agent", arguments: START }
    expect(agentToolCall(call("start_agent", wrapped))?.name).toBe("tests")
    const params = { params: { name: "ui" }, toolName: "stop_agent" }
    expect(agentToolCall(call("stop_agent", params))?.name).toBe("ui")
  })

  it("tells why one was refused, marked as an error or not", () => {
    const why = "There is an agent `tests` already (running)."
    const marked = call("start_agent", START, {
      state: "output-error",
      errorText: why,
    })
    expect(agentToolCall(marked)?.error).toBe(why)
    const plain = call("start_agent", START, { output: why })
    expect(agentToolCall(plain)?.error).toBe(why)
    const running = call("start_agent", START, { state: "input-available" })
    expect(agentToolCall(running)?.error).toBeNull()
  })

  it("lists the agents list_agents named", () => {
    const output = JSON.stringify({
      agents: [
        { name: "parent", agent_type: "codex", status: "idle" },
        { name: "ui", status: "from_a_later_version", status_for: "4m" },
      ],
    })
    expect(
      agentToolCall(call("list_agents", {}, { output }))?.agents
    ).toMatchObject([
      { name: "parent", status: "idle" },
      { name: "ui", status: null, statusFor: "4m" },
    ])
  })

  it("is no call of another agent's tool of the same name", () => {
    const other = call(
      "list_agents",
      {},
      { toolName: "list_agents", canonical: "other" }
    )
    expect(agentToolCall(other)).toBeNull()
  })
})

describe("finding what a call is about", () => {
  const agent = collabAgentFixture({
    name: "tests",
    task: "Fix them",
    run_id: "r2",
  })
  const run = (id: string): CollabRun => ({
    id,
    conversation_id: agent.conversation_id,
    state: "completed",
    request: "",
    steps: 0,
    reply: null,
    error: null,
    stopped_by: null,
    denied: [],
    created_at: "2026-12-31T08:00:00Z",
    ended_at: null,
  })
  const message = (over: Partial<CollabMessage>): CollabMessage => ({
    id: 1,
    from_id: 1,
    to_id: agent.conversation_id,
    kind: "task",
    run_id: "r1",
    state: "delivered",
    dropped: null,
    channel: "turn",
    delivery_id: null,
    ...over,
  })
  const told = message({ id: 2, kind: "message", run_id: "r2" })
  const tree = collabTreeFixture([agent], {
    runs: [run("r1"), run("r2")],
    messages: [message({}), told],
  })
  const parsed = (part: AdaptedToolCallPart) => agentToolCall(part)!

  it("finds the run an answer names, whatever the agent did since", () => {
    const started = parsed(call("start_agent", START, { output: STARTED }))
    expect(runOfCall(tree, 1, started)?.id).toBe("r1")
    expect(agentOfCall(tree, 1, started)).toBe(agent)
  })

  it("finds the agent by its name and task before there is an answer", () => {
    const calling = parsed(
      call("start_agent", START, { state: "input-available" })
    )
    expect(agentOfCall(tree, 1, calling)).toBe(agent)
    expect(runOfCall(tree, 1, calling)?.id).toBe("r1")
    // One that was refused for the name is not about whoever has it.
    const other = parsed(
      call("start_agent", { ...START, task: "Something else" })
    )
    expect(agentOfCall(tree, 1, other)).toBeNull()
    expect(runOfCall(tree, 1, other)).toBeNull()
    // Nor when it asked for the same work again.
    const again = parsed(
      call("start_agent", START, {
        state: "output-error",
        errorText: "There is an agent `tests` already (running).",
      })
    )
    expect(agentOfCall(tree, 1, again)).toBeNull()
    expect(runOfCall(tree, 1, again)).toBeNull()
  })

  it("is about nobody once it failed or was cancelled without a word", () => {
    const silent = { state: "output-error", output: null } as const
    const start = parsed(call("start_agent", START, silent))
    expect(start).toMatchObject({ failed: true, error: null })
    expect(agentOfCall(tree, 1, start)).toBeNull()
    expect(runOfCall(tree, 1, start)).toBeNull()
    expect(startedAgentSource(call("start_agent", START, silent), 1)).toBeNull()
    const tell = parsed(
      call("tell_agent", { name: "tests", message: "And?" }, silent)
    )
    expect(agentOfCall(tree, 1, tell)).toBeNull()
  })

  it("doesn't take one of the name for the one an answer names", () => {
    const output = STARTED.replace("r1", "r9")
    const started = parsed(call("start_agent", START, { output }))
    expect(agentOfCall(tree, 1, started)).toBeNull()
    expect(runOfCall(tree, 1, started)).toBeNull()
    const unknown = '{"name":"tests","status":"accepted","message_id":99}'
    const tell = parsed(
      call(
        "tell_agent",
        { name: "tests", message: "And?" },
        { output: unknown }
      )
    )
    expect(agentOfCall(tree, 1, tell)).toBeNull()
  })

  it("finds the run a message began or joined", () => {
    const output = '{"name":"tests","status":"delivered","message_id":2}'
    const tell = parsed(
      call("tell_agent", { name: "tests", message: "And?" }, { output })
    )
    expect(runOfCall(tree, 1, tell)?.id).toBe("r2")
    const parent = parsed(
      call("tell_agent", { name: "parent", message: "Which port?" })
    )
    expect(agentOfCall(tree, 7, parent)).toBeNull()
  })

  it("follows nothing of the parent's work from a word to it", () => {
    const up = message({
      id: 3,
      from_id: 9,
      to_id: agent.conversation_id,
      kind: "message",
      run_id: "r2",
    })
    const nested = collabTreeFixture([agent], {
      runs: [run("r2")],
      messages: [up],
    })
    const output = '{"name":"parent","status":"delivered","message_id":3}'
    const tell = parsed(
      call("tell_agent", { name: "parent", message: "Port?" }, { output })
    )
    expect(agentOfCall(nested, 9, tell)).toBeNull()
    expect(runOfCall(nested, 9, tell)).toBeNull()
  })

  it("knows which message had the last word in what it does now", () => {
    expect(speakingMessage(tree, 1, agent)).toBe(told)
    expect(speakingMessage(tree, 9, agent)).toBeNull()
    // Another agent, or itself, set it on this: what it was started with.
    const later = { ...agent, run_id: "r3" }
    expect(speakingMessage(tree, 1, later)?.id).toBe(1)
  })
})
