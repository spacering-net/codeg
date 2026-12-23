import { describe, expect, it } from "vitest"
import type { WorkTask } from "@/lib/types"
import { TaskListSync } from "./tasks-list-sync"

const row = (
  id: number,
  status: WorkTask["status"] = "todo",
  sort_order = id
) => ({ id, status, sort_order }) as WorkTask
const ids = (tasks: WorkTask[] | null) => tasks?.map((task) => task.id)

function listed(...rows: WorkTask[]) {
  const sync = new TaskListSync()
  sync.apply(sync.ask(null), null, rows)
  return sync
}

describe("TaskListSync", () => {
  it("does not let an older whole list undo a newer row, or bring back or lose a task", () => {
    const sync = listed(row(1), row(2))
    const list = sync.ask(null)
    sync.apply(sync.ask([1]), [1], [row(1, "running")])
    sync.apply(sync.ask([2]), [2], [])
    sync.apply(sync.ask([3]), [3], [row(3)])
    const { tasks } = sync.apply(list, null, [row(1), row(2)])
    expect(ids(tasks)).toEqual([1, 3])
    expect(tasks?.[0].status).toBe("running")
  })

  it("passes over answers older than what is held", () => {
    const sync = listed(row(1))
    const older = sync.ask([1])
    const olderList = sync.ask(null)
    sync.apply(sync.ask(null), null, [row(1, "done")])
    expect(sync.apply(older, [1], [row(1, "running")]).tasks).toBeNull()
    expect(sync.apply(olderList, null, [row(1), row(9)]).tasks).toBeNull()
  })

  it("keeps the server's order, and the other rows as they were", () => {
    const one = row(1, "todo", 5)
    const sync = listed(one, row(2, "todo", 7))
    const { tasks } = sync.apply(sync.ask([3]), [3], [row(3, "todo", 6)])
    expect(ids(tasks)).toEqual([1, 3, 2])
    expect(tasks?.[0]).toBe(one)
  })

  it("takes only the tasks asked for from a server that sends them all", () => {
    const sync = listed(row(1), row(2))
    const seq = sync.ask([1])
    sync.apply(sync.ask([2]), [2], [row(2, "failed")])
    const { tasks } = sync.apply(seq, [1], [row(1, "running"), row(2)])
    expect(tasks?.map((task) => task.status)).toEqual(["running", "failed"])
  })

  it("holds rows back until the whole list has come", () => {
    const sync = new TaskListSync()
    const list = sync.ask(null)
    expect(sync.add(row(2))).toBeNull()
    expect(sync.apply(sync.ask([1]), [1], [row(1, "review")])).toEqual({
      tasks: null,
      flipped: [],
    })
    const answer = sync.apply(list, null, [row(1), row(3)])
    expect(ids(answer.tasks)).toEqual([1, 2, 3])
    // History, not news.
    expect(answer.flipped).toEqual([])
    expect(sync.apply(sync.ask([1]), [1], [row(1, "review")]).flipped).toEqual(
      []
    )
  })

  it("adds a task just made, unless something newer of it is known", () => {
    const sync = listed(row(1))
    const beforeIt = sync.ask(null)
    expect(ids(sync.add(row(2)))).toEqual([1, 2])
    expect(ids(sync.apply(beforeIt, null, [row(1)]).tasks)).toEqual([1, 2])
    sync.apply(sync.ask([3]), [3], [row(3, "queued")])
    expect(sync.add(row(3))).toBeNull()
    sync.apply(sync.ask([4]), [4], [])
    expect(sync.add(row(4))).toBeNull()
  })

  it("tells of a status only from the newest request for the task", () => {
    const sync = listed(row(1, "running"))
    const first = sync.ask([1])
    const second = sync.ask(null)
    expect(sync.apply(first, [1], [row(1, "review")]).flipped).toEqual([])
    expect(ids(sync.apply(second, null, [row(1, "review")]).flipped)).toEqual([
      1,
    ])
    expect(sync.apply(sync.ask([1]), [1], [row(1, "review")]).flipped).toEqual(
      []
    )
  })
})
