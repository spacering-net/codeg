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

const START = {
  title: "Green tests",
  agent_type: "codex@work",
  task: "Fix them",
}
const STARTED =
  '{"session_id":7,"message":"Starting. Its report will wake you."}'

const LIST = `You are session 10198, in /work/codeg.

Started you:
  10180 · Plan the release · claude_code · running for 31m

Agents you started:
  10207 · Login API · codex · running for 23m, quiet for 18m
  10209 · untitled · codex · running for 3m
      last asked: Return {"result":"ok"} too

Other sessions at work:
  10150 · New home page · custom:mine · waiting 2m for the user: Run \`npm i\`

3 more ended earlier: call list_agents with cursor "1767312000000-10180".`

describe("agentToolCall", () => {
  const enveloped = (text: string) => [
    ["the bare text", text],
    ["an MCP result", JSON.stringify({ content: [{ type: "text", text }] })],
    [
      "a host's envelope",
      JSON.stringify({
        result: { content: [{ type: "text", text }] },
        error: null,
      }),
    ],
    ["Codex's record", `Wall time: 0.1 seconds\nOutput:\n${text}`],
  ]

  it.each(enveloped(STARTED))(
    "reads what start_agent answered from %s",
    (_, output) => {
      const started = agentToolCall(call("start_agent", START, { output }))
      expect(started).toMatchObject({
        tool: "start_agent",
        sessionId: 7,
        agentType: "codex",
        title: "Green tests",
        task: "Fix them",
        answer: "Starting. Its report will wake you.",
        error: null,
      })
    }
  )

  it("reads its arguments out of the envelopes hosts put around them", () => {
    const wrapped = { name: "start_agent", arguments: START }
    expect(agentToolCall(call("start_agent", wrapped))?.title).toBe(
      "Green tests"
    )
    // A model may write the id as text.
    const params = { params: { session_id: "7" }, toolName: "stop_agent" }
    expect(agentToolCall(call("stop_agent", params))?.sessionId).toBe(7)
  })

  it("tells why one was refused, marked as an error or not", () => {
    const why = "There are 8 agents at work already."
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

  it.each(enveloped(LIST))("reads a list from %s", (_, output) => {
    const listed = agentToolCall(call("list_agents", {}, { output }))
    expect(listed).toMatchObject({ failed: false, error: null })
    expect(listed?.listed).toEqual([
      {
        kind: "parent",
        sessions: [
          {
            id: 10180,
            title: "Plan the release",
            agent: "claude_code",
            status: "running for 31m",
            notes: [],
          },
        ],
      },
      {
        kind: "own",
        sessions: [
          {
            id: 10207,
            title: "Login API",
            agent: "codex",
            status: "running for 23m, quiet for 18m",
            notes: [],
          },
          {
            id: 10209,
            title: null,
            agent: "codex",
            status: "running for 3m",
            notes: ['last asked: Return {"result":"ok"} too'],
          },
        ],
      },
      {
        kind: "others",
        sessions: [
          {
            id: 10150,
            title: "New home page",
            agent: "custom:mine",
            status: "waiting 2m for the user: Run `npm i`",
            notes: [],
          },
        ],
      },
    ])
  })

  it("keeps the words of a list it can't read, and why there is none", () => {
    const list = (over: Partial<AdaptedToolCallPart>) =>
      agentToolCall(call("list_agents", {}, over))
    const alone = "You are session 1, in /work.\n\nNobody else is at work."
    expect(list({ output: alone })?.listed).toEqual([])
    for (const output of [
      "You are session 1, in /work.\n\nYour colleagues:\n  7 · UI",
      "Something else.",
    ]) {
      expect(list({ output })).toMatchObject({
        listed: null,
        answer: output,
        error: null,
      })
    }
    expect(
      list({ state: "output-error", errorText: "No such cursor." })
    ).toMatchObject({ listed: null, answer: null, error: "No such cursor." })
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
    title: "Green tests",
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
  const tell = (session_id: number, answer: object) =>
    parsed(
      call(
        "tell_agent",
        { session_id, message: "And?" },
        { output: JSON.stringify({ session_id, ...answer }) }
      )
    )

  it("finds the first run of the session it started", () => {
    const started = parsed(call("start_agent", START, { output: STARTED }))
    expect(agentOfCall(tree, 1, started)).toBe(agent)
    expect(runOfCall(tree, 1, started)?.id).toBe("r1")
    // Whatever it is called since.
    const renamed = { ...tree, agents: [{ ...agent, title: "Tests" }] }
    expect(agentOfCall(renamed, 1, started)?.title).toBe("Tests")
  })

  it("is about nobody until it says which session it started", () => {
    const waiting = { state: "input-available" } as const
    const input = { ...START, session_id: agent.conversation_id }
    const start = parsed(call("start_agent", input, waiting))
    expect(agentOfCall(tree, 1, start)).toBeNull()
    expect(runOfCall(tree, 1, start)).toBeNull()
  })

  it("is about nobody once it failed or was cancelled without a word", () => {
    const silent = { state: "output-error", output: null } as const
    const start = parsed(call("start_agent", START, silent))
    expect(start).toMatchObject({ failed: true, error: null })
    expect(agentOfCall(tree, 1, start)).toBeNull()
    expect(runOfCall(tree, 1, start)).toBeNull()
    expect(startedAgentSource(call("start_agent", START, silent), 1)).toBeNull()
  })

  it("finds the run a message began or joined", () => {
    const more = tell(7, { message_id: 2, message: "Delivered." })
    expect(agentOfCall(tree, 1, more)).toBe(agent)
    expect(runOfCall(tree, 1, more)?.id).toBe("r2")
  })

  it("finds nothing of a session that isn't in the tree", () => {
    const other = tell(99, { message_id: 57, message: "Delivered." })
    expect(agentOfCall(tree, 1, other)).toBeNull()
    expect(runOfCall(tree, 1, other)).toBeNull()
  })

  it("follows nothing of the parent's work from a word to it", () => {
    const below = collabAgentFixture({ conversation_id: 9, parent_id: 7 })
    const nested = collabTreeFixture([agent, below], {
      runs: [run("r2")],
      messages: [message({ id: 3, from_id: 9, kind: "message", run_id: "r2" })],
    })
    const up = tell(7, { message_id: 3, message: "Delivered." })
    expect(agentOfCall(nested, 9, up)).toBe(agent)
    expect(runOfCall(nested, 9, up)).toBeNull()
    expect(speakingMessage(nested, 9, agent)).toBeNull()
  })

  it("knows which message had the last word in what it does now", () => {
    expect(speakingMessage(tree, 1, agent)).toBe(told)
    expect(speakingMessage(tree, 9, agent)).toBeNull()
    // Another agent, or itself, set it on this: what it was started with.
    const later = { ...agent, run_id: "r3" }
    expect(speakingMessage(tree, 1, later)?.id).toBe(1)
  })
})
