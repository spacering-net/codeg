import type { WorkTask } from "@/lib/types"

type Status = WorkTask["status"]

/** What an answer brought (`TaskListSync.apply`). */
export interface TaskListAnswer {
  /** The list as it now is, or null when the answer brought nothing newer. */
  tasks: WorkTask[] | null
  /** The rows whose status changed since it was last told of. */
  flipped: WorkTask[]
}

/**
 * The task list, put together from answers for all of it and for single tasks
 * of it, which may come back in any order.
 *
 * Every request takes a number as it is sent (`ask`), and a request sent after
 * a change sees the change. So for each task the answer with the highest
 * number wins, and every answer newer than what is held is used at once —
 * whether or not a later request is still under way. A run of changes closer
 * together than an answer takes to come back therefore still shows as it goes.
 *
 * Telling the user of a status is stricter: only the answer to the newest
 * request for a task may (`flipped`), so nobody is told a task awaits review
 * when it is already known to have moved on.
 */
export class TaskListSync {
  private seq = 0
  private rows = new Map<number, WorkTask>()
  /** The newest answer used: for the whole list, and for a task since. */
  private listAnswer = 0
  private rowAnswer = new Map<number, number>()
  /** The newest request sent: for the whole list, and for a task since. */
  private listAsked = 0
  private rowAsked = new Map<number, number>()
  /** The statuses last told of; null until the first whole list, which is
   *  history rather than news. */
  private told: Map<number, Status> | null = null

  /** Whether the whole list has come once: until then the rows held are not
   *  the list. */
  get listed(): boolean {
    return this.listAnswer > 0
  }

  /** Numbers a request about to be sent, for `ids` or (null) the whole list. */
  ask(ids: readonly number[] | null): number {
    const seq = ++this.seq
    if (ids === null) {
      this.listAsked = seq
      this.rowAsked.clear()
    } else {
      for (const id of ids) this.rowAsked.set(id, seq)
    }
    return seq
  }

  /** Uses the answer to request `seq`. For `ids`, rows of other tasks are
   *  passed over (a server from before `ids` sends them all), and a task it
   *  does not have is gone. */
  apply(
    seq: number,
    ids: readonly number[] | null,
    answer: readonly WorkTask[]
  ): TaskListAnswer {
    const got = new Map(answer.map((task) => [task.id, task]))
    const about = ids ?? new Set([...this.rows.keys(), ...got.keys()])
    const flipped: WorkTask[] = []
    let used = ids === null && seq > this.listAnswer
    for (const id of about) {
      const held = Math.max(this.listAnswer, this.rowAnswer.get(id) ?? 0)
      if (seq <= held) continue
      used = true
      const row = got.get(id)
      if (row) this.rows.set(id, row)
      else this.rows.delete(id)
      if (ids !== null) this.rowAnswer.set(id, seq)
      if (this.told === null) continue
      const asked = Math.max(this.listAsked, this.rowAsked.get(id) ?? 0)
      if (seq < asked) continue
      if (!row) this.told.delete(id)
      else if (this.told.get(id) !== row.status) {
        this.told.set(id, row.status)
        flipped.push(row)
      }
    }
    if (ids === null && seq > this.listAnswer) {
      this.listAnswer = seq
      for (const [id, at] of this.rowAnswer) {
        if (at < seq) this.rowAnswer.delete(id)
      }
      this.told ??= new Map([...this.rows].map(([id, r]) => [id, r.status]))
    }
    return { tasks: used && this.listed ? this.sorted() : null, flipped }
  }

  /** Puts in a task just made, from the answer to making it. One already
   *  known is left alone: what is held of it is as new or newer. */
  add(task: WorkTask): WorkTask[] | null {
    if (this.rows.has(task.id) || this.rowAnswer.has(task.id)) return null
    this.rows.set(task.id, task)
    // Newer than any request under way, which may have been answered from
    // before the task was there.
    this.rowAnswer.set(task.id, ++this.seq)
    this.told?.set(task.id, task.status)
    return this.listed ? this.sorted() : null
  }

  /** The server's order (`work_task_service::list`). */
  private sorted(): WorkTask[] {
    return [...this.rows.values()].sort(
      (a, b) => a.sort_order - b.sort_order || a.id - b.id
    )
  }
}
