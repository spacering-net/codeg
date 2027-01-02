import { describe, expect, it } from "vitest"
import { applyToEdited, buildResult, computeMergeHunks } from "./merge-diff"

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

describe("applyToEdited", () => {
  // One conflict on line 2 (b), one insertion on both sides before the e
  const base = text("a", "b", "c", "d", "e")
  const ours = text("a", "B", "c", "d", "x", "e")
  const theirs = text("a", "b2", "c", "d", "y", "e")
  const hunks = computeMergeHunks(base, ours, theirs)
  const accept = (edited: string, ...ids: string[]) =>
    applyToEdited(
      base,
      edited,
      hunks,
      new Map(),
      new Map(ids.map((id) => [id, "left"]))
    )

  it.each([
    ["nothing", base, ours],
    [
      "lines right before and after the conflict",
      text("a", "1", "b", "2", "c", "d", "e"),
      text("a", "1", "B", "2", "c", "d", "x", "e"),
    ],
    [
      "over the conflict and its neighbours",
      text("a1", "b1", "c1", "d", "e"),
      text("a1", "B", "c1", "d", "x", "e"),
    ],
    [
      "the conflict away",
      text("a", "c", "d", "e"),
      text("a", "B", "c", "d", "x", "e"),
    ],
    [
      "at the place of the insertion",
      text("a", "b", "c", "d", "1", "e"),
      text("a", "B", "c", "d", "1", "x", "e"),
    ],
    [
      "with other line endings",
      "0\r\na\r\nb\r\nc\r\nd\r\ne",
      "0\r\na\r\nB\nc\r\nd\r\nx\ne",
    ],
  ])("accepts both after typing %s", (_what, edited, expected) => {
    expect(accept(edited, "hunk-0", "hunk-1")).toBe(expected)
  })

  // The typed block shares its blank line or its "}" with the conflict, so a
  // line diff can match either of the two
  it.each([
    [
      "above",
      text("a", "", "bar()", "", "foo {", "  x", "}", "c", "d"),
      text("a", "", "bar()", "c", "d"),
    ],
    [
      "below, with edits at both ends of the file",
      text("a2", "", "foo {", "  x", "}", "bar {", "}", "c", "d2"),
      text("a2", "bar {", "}", "c", "d2"),
    ],
    [
      "below, repeating a line in the middle too",
      text("a2", "", "foo {", "  x", "}", "bar {", "  x", " z", "}", "c", "d2"),
      text("a2", "bar {", "  x", " z", "}", "c", "d2"),
    ],
    [
      "both above and below, ending like the conflict",
      text("a", "note", "", "foo {", "  x", "}", "", "bar {", "  x", "}", "c"),
      text("a", "note", "", "bar {", "  x", "}", "c"),
    ],
  ])(
    "keeps a block typed next to a conflict: %s",
    (_where, edited, expected) => {
      const base = text("a", "", "foo {", "  x", "}", "c", "d")
      const ours = text("a", "c", "d")
      const theirs = text("a", " ", "foo2 {", "  y", "};", "c", "d")
      const hunks = computeMergeHunks(base, ours, theirs)
      expect(hunks).toMatchObject([
        { type: "conflict", baseStart: 1, baseCount: 4 },
      ])
      const accepted = new Map([[hunks[0].id, "left" as const]])
      expect(applyToEdited(base, edited, hunks, new Map(), accepted)).toBe(
        expected
      )
    }
  )

  it("removes nothing for an insertion when the lines around it changed", () => {
    expect(
      accept(text("a", "b", "c", "d(", "  1", ")", "e2"), "hunk-1").split("\n")
    ).toEqual(["a", "b", "c", "d(", "x", "  1", ")", "e2"])
  })

  it("leaves a change that is not accepted as it was typed", () => {
    expect(accept(text("a", "mine", "c", "d", "e"), "hunk-1")).toBe(
      text("a", "mine", "c", "d", "x", "e")
    )
  })
})
