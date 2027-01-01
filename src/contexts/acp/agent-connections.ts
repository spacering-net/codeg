import type { ConnectionsMap } from "@/contexts/acp/types"
import { holdCollabTree, useCollabTreeStore } from "@/hooks/use-collab-tree"
import { collabAgent, collabAgentIsAtWork } from "@/lib/collab"
import type { AgentType } from "@/lib/types"

/** How long an agent that is through stays attached: its last words arrive
 *  with the end of its turn. */
export const AGENT_DETACH_GRACE_MS = 2_000

/** Whether `conversationId` is at work for the agent that started it, as far as
 *  a tree held here says: what comes of it is that one's to hear. */
export function worksForAnother(conversationId: number): boolean {
  for (const tree of useCollabTreeStore.getState().trees.values()) {
    const agent = collabAgent(tree, conversationId)
    if (agent) return collabAgentIsAtWork(agent)
  }
  return false
}

interface Host {
  connections(): ConnectionsMap
  /** Again for one that is attached: it has another parent now. */
  attach(args: {
    connectionId: string
    parentConnectionId: string
    agentType: AgentType
    conversationId: number
  }): void
  detach(connectionId: string): void
}

/**
 * Attaches the agents that the conversations open in this window have at work,
 * whether or not a card of them is on screen: what one is parked on marks the
 * conversation that started it, and is answered there. Who is at work the
 * parent's own connection says (`agentsAtWork`), and where, the tree.
 */
export class AgentConnections {
  private host: Host | null = null
  /** What is attached, with the parent it was given. */
  private readonly attached = new Map<string, string>()
  private readonly leaving = new Map<string, ReturnType<typeof setTimeout>>()
  /** The trees read for it, by the conversation each was asked by. */
  private readonly trees = new Map<number, () => void>()
  private offTrees: (() => void) | null = null
  private due = false

  start(host: Host): () => void {
    this.host = host
    this.offTrees = useCollabTreeStore.subscribe(() => this.follow())
    this.follow()
    return () => {
      for (const connectionId of this.attached.keys()) host.detach(connectionId)
      this.host = null
      this.offTrees?.()
      for (const release of this.trees.values()) release()
      this.trees.clear()
      for (const timer of this.leaving.values()) clearTimeout(timer)
      this.leaving.clear()
      this.attached.clear()
    }
  }

  /** The connections, or a tree, changed. */
  follow(): void {
    if (this.due) return
    this.due = true
    // Attaching writes to the store this is called from.
    queueMicrotask(() => {
      this.due = false
      this.settle()
    })
  }

  private settle(): void {
    const host = this.host
    if (!host) return
    const parents = [...host.connections().values()]
      .filter(
        (conn) =>
          conn.agentsAtWork.length > 0 &&
          conn.status !== "disconnected" &&
          conn.status !== "error"
      )
      // An agent's own agents are its parent's as well: they are answered in
      // the conversation the user has open.
      .sort((a, b) => Number(a.isDelegationChild) - Number(b.isDelegationChild))

    const asked = new Set(
      parents.map((conn) => conn.agentsAtWork[0].conversation_id)
    )
    for (const [id, release] of this.trees) {
      if (asked.has(id)) continue
      this.trees.delete(id)
      release()
    }
    for (const id of asked) {
      if (!this.trees.has(id)) this.trees.set(id, holdCollabTree(id))
    }

    const { trees } = useCollabTreeStore.getState()
    const wanted = new Set<string>()
    for (const conn of parents) {
      const tree = trees.get(conn.agentsAtWork[0].conversation_id)
      for (const { conversation_id } of conn.agentsAtWork) {
        const agent = collabAgent(tree, conversation_id)
        const connectionId = agent?.connection_id
        if (!agent || !connectionId || connectionId === conn.connectionId) {
          continue
        }
        if (wanted.has(connectionId)) continue
        wanted.add(connectionId)
        const leaves = this.leaving.get(connectionId)
        if (leaves !== undefined) {
          clearTimeout(leaves)
          this.leaving.delete(connectionId)
        }
        if (this.attached.get(connectionId) === conn.connectionId) continue
        this.attached.set(connectionId, conn.connectionId)
        host.attach({
          connectionId,
          parentConnectionId: conn.connectionId,
          agentType: agent.agent_type,
          conversationId: conversation_id,
        })
      }
    }
    for (const connectionId of this.attached.keys()) {
      if (wanted.has(connectionId) || this.leaving.has(connectionId)) continue
      this.leaving.set(
        connectionId,
        setTimeout(() => {
          this.leaving.delete(connectionId)
          this.attached.delete(connectionId)
          this.host?.detach(connectionId)
        }, AGENT_DETACH_GRACE_MS)
      )
    }
  }
}
