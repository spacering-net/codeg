"use client"

// Event family: background activity and delegated children.

import type { BackgroundOutstandingTask } from "@/lib/types"

export const EMPTY_DELEGATED_CHILDREN: string[] = []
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
