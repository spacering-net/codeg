import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  AGENT_DETACH_GRACE_MS,
  AgentConnections,
  worksForAnother,
} from "@/contexts/acp/agent-connections"
import type { ConnectionState } from "@/contexts/acp/types"
import { useCollabTreeStore } from "@/hooks/use-collab-tree"
import type { CollabAgent } from "@/lib/collab"
import {
  collabAgentFixture as agent,
  collabTreeFixture,
} from "@/lib/collab-test-fixtures"

vi.mock("@/lib/api", () => ({ getCollabTree: () => new Promise(() => {}) }))
vi.mock("@/lib/platform", () => ({
  subscribe: async () => () => {},
  onTransportReconnect: () => null,
}))

const connections = new Map<string, ConnectionState>()
const attach = vi.fn()
const detach = vi.fn()
let agents: AgentConnections
let stop: () => void

function connection(
  connectionId: string,
  atWork: number[],
  over: Partial<ConnectionState> = {}
) {
  connections.set(connectionId, {
    connectionId,
    status: "connected",
    isDelegationChild: false,
    agentsAtWork: atWork.map((id) => ({
      conversation_id: id,
      title: `a${id}`,
    })),
    ...over,
  } as ConnectionState)
}

/** The tree as each of its agents would find it. */
function tree(...members: CollabAgent[]) {
  const held = collabTreeFixture(members)
  useCollabTreeStore.setState({
    trees: new Map(members.map((row) => [row.conversation_id, held])),
  })
}

async function follow() {
  agents.follow()
  await vi.advanceTimersByTimeAsync(0)
}

beforeEach(() => {
  vi.useFakeTimers()
  connections.clear()
  attach.mockClear()
  detach.mockClear()
  agents = new AgentConnections()
  stop = agents.start({ connections: () => connections, attach, detach })
})

afterEach(() => {
  stop()
  useCollabTreeStore.setState({ trees: new Map() })
  vi.useRealTimers()
})

describe("AgentConnections", () => {
  it("attaches the agents of an open conversation where the tree has them", async () => {
    tree(agent({ conversation_id: 7, connection_id: "conn-7" }))
    connection("root", [7])
    await follow()
    expect(attach).toHaveBeenCalledExactlyOnceWith({
      connectionId: "conn-7",
      parentConnectionId: "root",
      agentType: "codex",
      conversationId: 7,
    })
    await follow()
    expect(attach).toHaveBeenCalledTimes(1)
  })

  it("waits for one that isn't open yet", async () => {
    tree(agent({ conversation_id: 7, connection_id: null }))
    connection("root", [7])
    await follow()
    expect(attach).not.toHaveBeenCalled()
    tree(agent({ conversation_id: 7, connection_id: "conn-7" }))
    await vi.advanceTimersByTimeAsync(0)
    expect(attach).toHaveBeenCalledTimes(1)
  })

  it("has an agent's own agents answered in the conversation the user has open", async () => {
    tree(
      agent({ conversation_id: 7, connection_id: "conn-7" }),
      agent({ conversation_id: 8, parent_id: 7, connection_id: "conn-8" })
    )
    connection("conn-7", [8], { isDelegationChild: true })
    connection("root", [7, 8])
    await follow()
    expect(
      attach.mock.calls.map(([args]) => [
        args.connectionId,
        args.parentConnectionId,
      ])
    ).toEqual([
      ["conn-7", "root"],
      ["conn-8", "root"],
    ])
  })

  it("gives them the connection the conversation went on in", async () => {
    tree(agent({ conversation_id: 7, connection_id: "conn-7" }))
    connection("root", [7])
    await follow()
    connections.delete("root")
    connection("root-2", [7])
    await follow()
    await vi.advanceTimersByTimeAsync(AGENT_DETACH_GRACE_MS)
    expect(detach).not.toHaveBeenCalled()
    expect(attach).toHaveBeenCalledTimes(2)
    expect(attach.mock.lastCall?.[0]).toMatchObject({
      connectionId: "conn-7",
      parentConnectionId: "root-2",
    })
  })

  it("lets go of all of them when it stops", async () => {
    tree(agent({ conversation_id: 7, connection_id: "conn-7" }))
    connection("root", [7])
    await follow()
    stop()
    expect(detach).toHaveBeenCalledExactlyOnceWith("conn-7")
  })

  it("lets go of one a moment after it is through", async () => {
    tree(agent({ conversation_id: 7, connection_id: "conn-7" }))
    connection("root", [7])
    await follow()
    connection("root", [])
    await follow()
    expect(detach).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(AGENT_DETACH_GRACE_MS)
    expect(detach).toHaveBeenCalledExactlyOnceWith("conn-7")
  })

  it("keeps one that goes on before that", async () => {
    tree(agent({ conversation_id: 7, connection_id: "conn-7" }))
    connection("root", [7])
    await follow()
    connection("root", [])
    await follow()
    connection("root", [7])
    await follow()
    await vi.advanceTimersByTimeAsync(AGENT_DETACH_GRACE_MS)
    expect(detach).not.toHaveBeenCalled()
    expect(attach).toHaveBeenCalledTimes(1)
  })
})

describe("worksForAnother", () => {
  it("is so of an agent for as long as it has work left", () => {
    tree(
      agent({ conversation_id: 7, status: "running" }),
      agent({ conversation_id: 8, status: "completed" })
    )
    expect(worksForAnother(7)).toBe(true)
    // What the user asks of it then is the user's to hear of.
    expect(worksForAnother(8)).toBe(false)
    expect(worksForAnother(1)).toBe(false)
  })
})
