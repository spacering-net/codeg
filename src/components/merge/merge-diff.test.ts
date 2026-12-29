import { describe, expect, it } from "vitest"
import { buildResult, computeMergeHunks } from "./merge-diff"

const text = (...lines: string[]) => lines.join("\n")

/** The merged file when every conflict is resolved with `side`. */
function resolve(
  base: string,
  ours: string,
  theirs: string,
  side: "left" | "right"
): string {
  const hunks = computeMergeHunks(base, ours, theirs)
  const applied = new Map(
    hunks.map((h) => [
      h.id,
      h.type === "conflict" ? side : h.leftHunk ? "left" : "right",
    ])
  )
  return buildResult(base, hunks, applied)
}

describe("computeMergeHunks", () => {
  it("keeps the line after an insertion both sides made", () => {
    const base = text("a", "b", "c")
    const both = text("a", "x", "b", "c")
    expect(computeMergeHunks(base, both, both)).toMatchObject([
      { type: "left-only", baseStart: 1, baseCount: 0 },
    ])
    expect(resolve(base, both, both, "left")).toBe(both)
  })

  it("keeps the line after two different insertions at the same place", () => {
    const base = text("a", "b", "c")
    const ours = text("a", "x", "b", "c")
    const theirs = text("a", "y", "z", "b", "c")
    expect(computeMergeHunks(base, ours, theirs)).toMatchObject([
      { type: "conflict", baseStart: 1, baseCount: 0 },
    ])
    expect(resolve(base, ours, theirs, "left")).toBe(ours)
    expect(resolve(base, ours, theirs, "right")).toBe(theirs)
  })

  it("keeps the lines of a conflict that the chosen side left alone", () => {
    const base = text("a", "b", "c", "d")
    const ours = text("a", "B", "c", "d")
    const theirs = text("a", "b2", "c2", "d")
    expect(resolve(base, ours, theirs, "left")).toBe(ours)
    expect(resolve(base, ours, theirs, "right")).toBe(theirs)
  })

  it("makes one conflict of a change that overlaps several on the other side", () => {
    const base = text("a", "b", "c", "d", "e")
    const ours = text("a", "1", "2", "3", "e")
    const theirs = text("a", "B", "c", "D", "e")
    expect(computeMergeHunks(base, ours, theirs)).toMatchObject([
      { type: "conflict", baseStart: 1, baseCount: 3 },
    ])
    expect(resolve(base, ours, theirs, "left")).toBe(ours)
    expect(resolve(base, ours, theirs, "right")).toBe(theirs)
  })

  it("applies changes in different places from both sides", () => {
    const base = text("a", "b", "c", "d")
    const ours = text("a", "B", "c", "d")
    const theirs = text("a", "b", "c", "d", "e")
    expect(resolve(base, ours, theirs, "left")).toBe(
      text("a", "B", "c", "d", "e")
    )
  })
})
