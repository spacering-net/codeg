"use client"

// Event family: background activity and the agents at work.

import type { AgentAtWork, BackgroundOutstandingTask } from "@/lib/types"

export const EMPTY_AGENTS_AT_WORK: AgentAtWork[] = []
export const EMPTY_BACKGROUND_TASKS: readonly BackgroundOutstandingTask[] = []

/** Whether two outstanding-task sets list the same tasks, the same way. */
export function sameBackgroundTasks(
  a: readonly BackgroundOutstandingTask[],
  b: readonly BackgroundOutstandingTask[]
): boolean {
  if (a === b) return true
  if (a.length !== b.length) return false
  return a.every((task, i) => {
    const other = b[i]
    return (
      task.task_id === other.task_id &&
      task.kind === other.kind &&
      (task.tool_use_id ?? null) === (other.tool_use_id ?? null) &&
      (task.description ?? null) === (other.description ?? null) &&
      task.started_at_ms === other.started_at_ms
    )
  })
}

/** Whether two sets of agents at work are the same, in the same order. */
export function sameAgentsAtWork(
  a: readonly AgentAtWork[],
  b: readonly AgentAtWork[]
): boolean {
  if (a === b) return true
  return (
    a.length === b.length &&
    a.every(
      (agent, i) =>
        agent.conversation_id === b[i].conversation_id &&
        agent.title === b[i].title
    )
  )
}
