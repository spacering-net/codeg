import { describe, expect, it } from "vitest"
import type { WorkTask, WorkTaskStatus } from "@/lib/types"
import { guideMode, guideModeSends } from "./task-guide-mode"

function task(overrides?: Partial<WorkTask>): WorkTask {
  return {
    id: 7,
    folder_id: 1,
    title: "Fix login",
    config: null,
    status: "running",
    failure_reason: null,
    last_error: null,
    run_seq: 2,
    sort_order: 1,
    worktree_folder_id: 9,
    conversation_id: 3,
    connection_id: null,
    base_branch: "main",
    base_sha: "abc",
    work_branch: "task/7",
    cleanup_state: null,
    verdict: null,
    result_summary: null,
    files_changed: 0,
    additions: 0,
    deletions: 0,
    merge_commit: null,
    preflight: null,
    archived_at: null,
    scheduled_at: null,
    created_at: "2026-08-01T00:00:00Z",
    updated_at: "2026-08-01T00:00:00Z",
    started_at: null,
    settled_at: null,
    finished_at: null,
    ...overrides,
  }
}

describe("guideMode", () => {
  it("guides the run the box was opened on, waiting on a request included", () => {
    expect(guideMode(task(), 2)).toBe("guide")
    expect(guideMode(task({ status: "awaiting_input" }), 2)).toBe("guide")
  })

  it("asks before guiding a run the text was not written for", () => {
    expect(guideMode(task({ run_seq: 3 }), 2)).toBe("otherRun")
    // Sent another way first (a follow-up, a restart): the run it started is
    // the user's own.
    expect(guideMode(task({ run_seq: 3 }), null)).toBe("guide")
  })

  it("sends the text the way the task takes it once the run is over", () => {
    const cases: [WorkTaskStatus, string][] = [
      ["todo", "note"],
      ["queued", "note"],
      ["preparing", "starting"],
      ["review", "followUp"],
      ["merging", "merging"],
      ["failed", "retry"],
      ["canceled", "requeue"],
      ["done", "done"],
    ]
    for (const [status, mode] of cases) {
      expect(guideMode(task({ status }), 2)).toBe(mode)
    }
  })

  it("takes a merge-queued task out of the queue before following it up", () => {
    expect(
      guideMode(
        task({
          status: "review",
          merge_queued: {
            message: null,
            delete_worktree: true,
            queued_at: "2026-08-01T00:00:00Z",
          },
        }),
        2
      )
    ).toBe("mergeQueued")
  })

  it("sends nothing to an archived task, whatever its status", () => {
    expect(guideMode(task({ archived_at: "2026-08-01T00:00:00Z" }), 2)).toBe(
      "archived"
    )
  })

  it("sends nothing to a task no longer on the board", () => {
    expect(guideMode(task(), 2, true)).toBe("gone")
  })

  it("only sends where something takes the text", () => {
    expect(guideModeSends("guide")).toBe(true)
    expect(guideModeSends("note")).toBe(true)
    expect(guideModeSends("requeue")).toBe(true)
    expect(guideModeSends("starting")).toBe(false)
    expect(guideModeSends("merging")).toBe(false)
    expect(guideModeSends("mergeQueued")).toBe(false)
    expect(guideModeSends("done")).toBe(false)
    expect(guideModeSends("gone")).toBe(false)
  })
})
