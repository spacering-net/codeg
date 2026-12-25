import { readFileSync } from "node:fs"
import { join } from "node:path"
import { describe, expect, it } from "vitest"

import { buildMessageNavEntries } from "@/components/message/message-nav-entries"
import { parseTranscriptPage, type TranscriptPage } from "@/lib/agent-contract"
import { earlierTurnsOf, type EarlierTurns } from "./timeline-turns"

const TEXT = {
  attachedResources: "Attached",
  toolCallFailed: "Failed",
  pageHandoffName: () => "page",
}

/** The navigator's rows of a history that is all above the window. */
function rowsOf(earlier: EarlierTurns) {
  return buildMessageNavEntries({
    earlier,
    earlierUserCount: 0,
    loadedTurns: [],
    threadIndexByTurnId: new Map(),
  })
}

function page(value: unknown): TranscriptPage {
  const parsed = parseTranscriptPage(value)
  if (!parsed) throw new Error("not a page")
  return parsed
}

describe("earlierTurnsOf", () => {
  // `full` is a page of a transcript and `outline` the items the backend's
  // `Transcript::outline` keeps of it (the Rust test checks that side).
  const vector = JSON.parse(
    readFileSync(
      join(
        process.cwd(),
        "src-tauri/crates/codeg-acp/src/acp/session_state/transcript",
        "outline_vector.json"
      ),
      "utf8"
    )
  )
  const full = rowsOf(earlierTurnsOf(page(vector.full), TEXT))
  const outline = rowsOf(
    earlierTurnsOf(page({ ...vector.full, items: vector.outline }), TEXT)
  )

  it("lists an outline exactly like the whole history", () => {
    // A file's id names the reply's first item, which the outline may lack.
    const bare = (rows: typeof full) =>
      rows.map((row) => ({
        ...row,
        files: row.files.map(({ path, additions, deletions, diff }) => ({
          path,
          additions,
          deletions,
          diff,
        })),
      }))
    expect(bare(outline)).toEqual(bare(full))
    expect(outline).toHaveLength(vector.user_messages)
  })

  it("exercises what the outline has to keep", () => {
    expect(
      full.map((row) => [row.ordinal, row.turnId, row.turnIndex, row.label])
    ).toEqual([
      [
        1,
        "u1",
        0,
        "Make the parser stream its output, then update the docs and the changelog so ...",
      ],
      [2, "u2", 1, "User message"],
      [3, "u3", 2, ""],
      [4, "u3s", 2, "one more thing"],
      [5, "u5", 4, "Now the tests"],
    ])
    expect(full[0].files.map((file) => file.path)).toEqual([
      "/repo/src/parser.rs",
      "/repo/docs/streaming.md",
      "/repo/src/b.ts",
      "/repo/CHANGELOG.md",
      "/repo/README.md",
      "/repo/src/lib.rs",
    ])
    expect(full[0].files[0]).toMatchObject({ additions: 3, deletions: 1 })
    const diffOf = (path: string) =>
      full[0].files.find((file) => file.path === path)?.diff
    // A diff the agent printed is used as it is; a failed call's is not.
    expect(diffOf("/repo/CHANGELOG.md")).toMatch(/^Updated\n@@ /)
    expect(diffOf("/repo/src/lib.rs")).toContain("+mod b;")
    // The delegation that ran, not the one refused.
    expect(full[1].subAgents.map((s) => s.parentToolUseId)).toEqual(["c-del"])
  })
})
