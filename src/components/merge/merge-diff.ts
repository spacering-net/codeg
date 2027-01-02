/**
 * Line-level diff engine for three-way merge.
 *
 * Computes diffs between base↔ours and base↔theirs, then aligns
 * them into MergeHunks classified as left-only, right-only, or conflict.
 */

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

export interface DiffHunk {
  /** Start index in the "old" (base) array, 0-based */
  baseStart: number
  /** Number of lines removed from base (0 = pure insertion) */
  baseCount: number
  /** Replacement lines from the "new" side */
  newLines: string[]
}

export type HunkStatus = "pending" | "applied" | "ignored"

export interface MergeHunk {
  id: string
  /** Start index in base lines, 0-based */
  baseStart: number
  /** Number of base lines covered */
  baseCount: number
  /** Diff hunk from ours (left) side, null if unchanged */
  leftHunk: DiffHunk | null
  /** Diff hunk from theirs (right) side, null if unchanged */
  rightHunk: DiffHunk | null
  type: "left-only" | "right-only" | "conflict"
}

// ---------------------------------------------------------------------------
// LCS-based line diff
// ---------------------------------------------------------------------------

/**
 * Compute the Longest Common Subsequence table for two string arrays.
 * Returns a 2D array where dp[i][j] = LCS length for a[0..i-1], b[0..j-1].
 */
function lcsTable(a: string[], b: string[]): number[][] {
  const m = a.length
  const n = b.length
  const dp: number[][] = Array.from({ length: m + 1 }, () =>
    new Array<number>(n + 1).fill(0)
  )
  for (let i = 1; i <= m; i++) {
    for (let j = 1; j <= n; j++) {
      if (a[i - 1] === b[j - 1]) {
        dp[i][j] = dp[i - 1][j - 1] + 1
      } else {
        dp[i][j] = Math.max(dp[i - 1][j], dp[i][j - 1])
      }
    }
  }
  return dp
}

/**
 * Backtrack the LCS table to produce edit operations.
 * Returns an array of { type, aIdx, bIdx } entries.
 */
interface EditOp {
  type: "equal" | "delete" | "insert"
  aIdx: number // index in a (-1 for insert)
  bIdx: number // index in b (-1 for delete)
}

function backtrackLCS(a: string[], b: string[], dp: number[][]): EditOp[] {
  const ops: EditOp[] = []
  let i = a.length
  let j = b.length

  while (i > 0 || j > 0) {
    if (i > 0 && j > 0 && a[i - 1] === b[j - 1]) {
      ops.push({ type: "equal", aIdx: i - 1, bIdx: j - 1 })
      i--
      j--
    } else if (j > 0 && (i === 0 || dp[i][j - 1] >= dp[i - 1][j])) {
      ops.push({ type: "insert", aIdx: -1, bIdx: j - 1 })
      j--
    } else {
      ops.push({ type: "delete", aIdx: i - 1, bIdx: -1 })
      i--
    }
  }

  return ops.reverse()
}

/**
 * Compute line-level diff hunks between old (a) and new (b) arrays.
 */
export function computeLineDiff(a: string[], b: string[]): DiffHunk[] {
  const dp = lcsTable(a, b)
  const ops = backtrackLCS(a, b, dp)

  const hunks: DiffHunk[] = []
  let idx = 0

  while (idx < ops.length) {
    const op = ops[idx]

    if (op.type === "equal") {
      idx++
      continue
    }

    // Start of a change region
    let baseStart = op.type === "delete" ? op.aIdx : -1
    let baseCount = 0
    const newLines: string[] = []

    while (idx < ops.length && ops[idx].type !== "equal") {
      const cur = ops[idx]
      if (cur.type === "delete") {
        if (baseStart === -1) baseStart = cur.aIdx
        baseCount++
      } else {
        // insert
        if (baseStart === -1) {
          // Pure insertion — position it at the next base line
          // Find the previous equal op's aIdx + 1, or 0
          baseStart = findInsertionPoint(ops, idx)
        }
        newLines.push(b[cur.bIdx])
      }
      idx++
    }

    hunks.push({ baseStart, baseCount, newLines })
  }

  return hunks
}

/**
 * For a pure insertion (no deletes in this hunk), determine
 * where in the base array to anchor it.
 */
function findInsertionPoint(ops: EditOp[], currentIdx: number): number {
  // Walk backwards to find the last "equal" or "delete" op
  for (let k = currentIdx - 1; k >= 0; k--) {
    if (ops[k].type === "equal" || ops[k].type === "delete") {
      return ops[k].aIdx + 1
    }
  }
  // If nothing found, insert at start
  return 0
}

// ---------------------------------------------------------------------------
// Three-way merge hunk computation
// ---------------------------------------------------------------------------

interface RangedHunk {
  baseStart: number
  baseEnd: number // exclusive
  hunk: DiffHunk
  side: "left" | "right"
}

/**
 * One side's version of the base lines [baseStart, baseEnd): its hunks of the
 * group, plus the base lines between them that only the other side changed.
 */
function hunkOfSide(
  baseLines: string[],
  group: RangedHunk[],
  side: RangedHunk["side"],
  baseStart: number,
  baseEnd: number
): DiffHunk {
  const newLines: string[] = []
  let cursor = baseStart
  for (const { hunk, side: hunkSide } of group) {
    if (hunkSide !== side) continue
    newLines.push(...baseLines.slice(cursor, hunk.baseStart), ...hunk.newLines)
    cursor = hunk.baseStart + hunk.baseCount
  }
  newLines.push(...baseLines.slice(cursor, baseEnd))
  return { baseStart, baseCount: baseEnd - baseStart, newLines }
}

/**
 * Given diff hunks from base→ours and base→theirs, produce
 * a list of MergeHunks sorted by base position.
 */
export function computeMergeHunks(
  base: string,
  ours: string,
  theirs: string
): MergeHunk[] {
  const baseLines = base.split("\n")
  const oursLines = ours.split("\n")
  const theirsLines = theirs.split("\n")

  const leftDiffs = computeLineDiff(baseLines, oursLines)
  const rightDiffs = computeLineDiff(baseLines, theirsLines)

  // Convert to ranged hunks for overlap detection
  const ranged: RangedHunk[] = []

  for (const h of leftDiffs) {
    ranged.push({
      baseStart: h.baseStart,
      baseEnd: h.baseStart + Math.max(h.baseCount, 1), // at least 1 for insertions
      hunk: h,
      side: "left",
    })
  }
  for (const h of rightDiffs) {
    ranged.push({
      baseStart: h.baseStart,
      baseEnd: h.baseStart + Math.max(h.baseCount, 1),
      hunk: h,
      side: "right",
    })
  }

  // Sort by baseStart, then by side (left first)
  ranged.sort(
    (a, b) => a.baseStart - b.baseStart || (a.side === "left" ? -1 : 1)
  )

  // Group hunks that overlap; hunks of one side never overlap each other
  const groups: RangedHunk[][] = []
  let groupEnd = -1
  for (const r of ranged) {
    if (r.baseStart < groupEnd) groups[groups.length - 1].push(r)
    else groups.push([r])
    groupEnd = Math.max(groupEnd, r.baseEnd)
  }

  const mergeHunks: MergeHunk[] = groups.map((group, index) => {
    const id = `hunk-${index}`
    const { baseStart, hunk, side } = group[0]

    if (group.length === 1) {
      // Single-side change
      return {
        id,
        baseStart,
        baseCount: hunk.baseCount,
        leftHunk: side === "left" ? hunk : null,
        rightHunk: side === "right" ? hunk : null,
        type: side === "left" ? "left-only" : "right-only",
      }
    }

    // The base lines the group really replaces: none if both sides only insert
    const baseEnd = Math.max(
      ...group.map((r) => r.hunk.baseStart + r.hunk.baseCount)
    )
    const leftHunk = hunkOfSide(baseLines, group, "left", baseStart, baseEnd)
    const rightHunk = hunkOfSide(baseLines, group, "right", baseStart, baseEnd)
    // Both sides made the same change: treat as left-only (auto-applicable)
    const identical =
      leftHunk.newLines.length === rightHunk.newLines.length &&
      leftHunk.newLines.every((line, k) => line === rightHunk.newLines[k])

    return {
      id,
      baseStart,
      baseCount: baseEnd - baseStart,
      leftHunk,
      rightHunk: identical ? null : rightHunk,
      type: identical ? "left-only" : "conflict",
    }
  })

  // Sort by baseStart
  mergeHunks.sort((a, b) => a.baseStart - b.baseStart)

  return mergeHunks
}

// ---------------------------------------------------------------------------
// Result builder
// ---------------------------------------------------------------------------

export interface AppliedHunkInfo {
  id: string
  side: "left" | "right"
}

/**
 * Build the result content by starting from base and applying
 * hunks that have been accepted.
 *
 * @param base     Original base content
 * @param hunks    All merge hunks
 * @param applied  Map of hunk id → which side was applied
 */
export function buildResult(
  base: string,
  hunks: MergeHunk[],
  applied: Map<string, "left" | "right">
): string {
  const baseLines = base.split("\n")
  const result: string[] = []
  let baseIdx = 0

  // Process hunks in order of baseStart
  const sorted = [...hunks].sort((a, b) => a.baseStart - b.baseStart)

  for (const hunk of sorted) {
    // Copy unchanged base lines before this hunk
    while (baseIdx < hunk.baseStart) {
      result.push(baseLines[baseIdx])
      baseIdx++
    }

    const appliedSide = applied.get(hunk.id)

    if (appliedSide) {
      // Apply the chosen side's content
      const diffHunk = appliedSide === "left" ? hunk.leftHunk : hunk.rightHunk
      if (diffHunk) {
        result.push(...diffHunk.newLines)
      }
      // Skip over the base lines that were replaced
      baseIdx = hunk.baseStart + hunk.baseCount
    } else {
      // Not applied — keep base content
      for (let i = 0; i < hunk.baseCount; i++) {
        if (baseIdx < baseLines.length) {
          result.push(baseLines[baseIdx])
          baseIdx++
        }
      }
    }
  }

  // Copy remaining base lines
  while (baseIdx < baseLines.length) {
    result.push(baseLines[baseIdx])
    baseIdx++
  }

  return result.join("\n")
}

// ---------------------------------------------------------------------------
// Edits typed into the result
// ---------------------------------------------------------------------------

/** Where a hunk's text is in the built result, in 0-based lines. */
export interface HunkRange {
  hunk: MergeHunk
  start: number
  count: number
}

/** The lines each hunk takes up in `buildResult(base, hunks, applied)`. */
export function hunkRanges(
  hunks: MergeHunk[],
  applied: Map<string, "left" | "right">
): HunkRange[] {
  let shift = 0
  return [...hunks]
    .sort((a, b) => a.baseStart - b.baseStart)
    .map((hunk) => {
      const side = applied.get(hunk.id)
      const chosen = side === "left" ? hunk.leftHunk : hunk.rightHunk
      const count = side ? (chosen?.newLines.length ?? 0) : hunk.baseCount
      const start = hunk.baseStart + shift
      shift += count - hunk.baseCount
      return { hunk, start, count }
    })
}

/** Line diff that skips what both texts start and end with. */
function diffEdits(a: string[], b: string[]): DiffHunk[] {
  let head = 0
  while (head < a.length && head < b.length && a[head] === b[head]) head++
  let tail = 0
  while (
    tail < a.length - head &&
    tail < b.length - head &&
    a[a.length - 1 - tail] === b[b.length - 1 - tail]
  ) {
    tail++
  }
  return computeLineDiff(
    a.slice(head, a.length - tail),
    b.slice(head, b.length - tail)
  ).map((edit) => ({ ...edit, baseStart: edit.baseStart + head }))
}

/**
 * Find hunks of the built result again in the text the user made of it.
 * Lines typed right before or after a hunk stay outside of it.
 */
export function locateInEdited(
  ranges: HunkRange[],
  built: string,
  edited: string
): HunkRange[] {
  if (built === edited) return ranges
  const builtLines = built.split(/\r?\n/)
  const editedLines = edited.split(/\r?\n/)
  const edits = diffEdits(builtLines, editedLines)

  const startInEdited = (line: number) => {
    let shift = 0
    for (const { baseStart, baseCount, newLines } of edits) {
      if (baseStart + baseCount <= line) {
        shift += newLines.length - baseCount
      } else {
        // An edit across the border: its first lines belong before the hunk
        const before = line - baseStart
        if (before > 0) shift += Math.min(before, newLines.length) - before
        break
      }
    }
    return line + shift
  }
  const endInEdited = (line: number) => {
    let shift = 0
    for (const { baseStart, baseCount, newLines } of edits) {
      if (baseStart >= line) break
      shift += newLines.length - baseCount
      // An edit across the border: its last lines belong after the hunk
      const after = baseStart + baseCount - line
      if (after > 0) shift += after - Math.min(after, newLines.length)
    }
    return line + shift
  }

  return ranges.map(({ hunk, start, count }) => {
    const from = startInEdited(start)
    // No lines of its own: whatever is there now was typed
    if (count === 0) return { hunk, start: from, count }
    const to = Math.max(from, endInEdited(start + count))

    // Typed lines that repeat some of the hunk (a blank line, a "}") can be
    // taken for them, which puts what was typed next to the hunk inside it. If
    // the hunk's own lines are still there in one piece, it is only those.
    const own = builtLines.slice(start, start + count)
    const findOwn = (first: number, end: number) => {
      for (let at = first; at + count <= end; at++) {
        if (own.every((line, i) => line === editedLines[at + i])) return at
      }
      return -1
    }
    let at = findOwn(from, to)
    // Or among the lines typed right before and after
    if (at < 0) at = findOwn(endInEdited(start), startInEdited(start + count))
    if (at >= 0) return { hunk, start: at, count }

    return { hunk, start: from, count: to - from }
  })
}

/**
 * Accept more hunks in a result the user may have edited: only the lines of
 * the newly accepted hunks are replaced, everything else stays as typed.
 *
 * @param built    `buildResult(base, hunks, before)`, what the edits started from
 * @param edited   The text as it is now
 * @param hunks    All merge hunks
 * @param before   The hunks applied in `built`
 * @param after    The hunks to have applied
 */
export function applyToEdited(
  built: string,
  edited: string,
  hunks: MergeHunk[],
  before: Map<string, "left" | "right">,
  after: Map<string, "left" | "right">
): string {
  const lines = edited.split("\n")
  const result: string[] = []
  let cursor = 0
  for (const { hunk, start, count } of locateInEdited(
    hunkRanges(hunks, before),
    built,
    edited
  )) {
    const side = after.get(hunk.id)
    if (!side || side === before.get(hunk.id)) continue
    const chosen = side === "left" ? hunk.leftHunk : hunk.rightHunk
    result.push(...lines.slice(cursor, start), ...(chosen?.newLines ?? []))
    cursor = Math.max(cursor, start + count)
  }
  result.push(...lines.slice(cursor))
  return result.join("\n")
}
