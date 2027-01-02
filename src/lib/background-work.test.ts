import { describe, expect, it } from "vitest"

import { waitsForBackgroundWork } from "./background-work"
import type { BackgroundWork } from "./types"

const AGENT: BackgroundWork = { kind: "agent", name: "Review" }
const SHELL: BackgroundWork = { kind: "shell", name: "pnpm dev" }

describe("waitsForBackgroundWork", () => {
  it("waits for sub-agents and workflows behind an ended turn", () => {
    const left = (...background_work: BackgroundWork[]) =>
      waitsForBackgroundWork({ status: "pending_review", background_work })
    expect(left(SHELL, AGENT)).toBe(true)
    expect(left({ kind: "workflow", name: "Release" })).toBe(true)
    // These may run for good.
    expect(left(SHELL)).toBe(false)
    expect(left({ kind: "monitor", name: "Logs" })).toBe(false)
    expect(left()).toBe(false)
  })

  it("waits for nothing while a turn runs, or once the work is lost", () => {
    const background_work = [AGENT]
    for (const status of ["in_progress", "completed", "cancelled"])
      expect(waitsForBackgroundWork({ status, background_work })).toBe(false)
    expect(
      waitsForBackgroundWork({
        status: "pending_review",
        cut_off_at: "2026-12-27T00:00:00Z",
        background_work,
      })
    ).toBe(false)
    expect(waitsForBackgroundWork({ status: "pending_review" })).toBe(false)
  })
})
