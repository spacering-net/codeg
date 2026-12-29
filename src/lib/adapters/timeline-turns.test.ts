import { readFileSync } from "node:fs"
import { join } from "node:path"
import { describe, expect, it } from "vitest"

import { buildMessageNavEntries } from "@/components/message/message-nav-entries"
import {
  parseTranscriptPage,
  type Item,
  type TranscriptPage,
} from "@/lib/agent-contract"
import { adaptTimelineTurn } from "./ai-elements-adapter"
import {
  earlierTurnsOf,
  lastPromptIdOf,
  legacyTurnOfMessage,
  type EarlierTurns,
} from "./timeline-turns"
import { timelineViewsOf } from "./timeline-views"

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

describe("lastPromptIdOf", () => {
  const message = (id: string, more: object): Item => ({
    id,
    turn_id: "t1",
    status: "completed",
    type: "user_message",
    source: "prompt",
    content: [{ type: "text", text: id }],
    ...more,
  })
  const idOf = (...items: Item[]) =>
    lastPromptIdOf(timelineViewsOf(items, [], false))

  it("is what the last message was sent under", () => {
    const first = message("u1", { op_id: "op-1" })
    const second = message("u2", { op_id: "op-2" })
    expect(idOf(first, second)).toBe("op-2")
    // Taken back, or a sub-agent's, it isn't the conversation's last.
    expect(idOf(first, { ...second, status: "retracted" })).toBe("op-1")
    expect(idOf(first, { ...second, parent_id: "task" })).toBe("op-1")
  })

  it("is none for a message typed elsewhere, or without one", () => {
    const sent = message("u1", { op_id: "op-1" })
    expect(idOf(sent, message("u2", {}))).toBeUndefined()
    expect(idOf()).toBeUndefined()
  })
})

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

  it("lists a loaded message whose calls were cut like the whole", () => {
    // Of a call that was cut, the window keeps what the outline does (the Rust
    // tests check that side).
    const outlined = page({ seq: 1, items: vector.outline }).items ?? []
    const items = page(vector.full).items ?? []
    const cut = items.map((item): Item => {
      if (item.type !== "tool_call") return item
      const kept = outlined.find((other) => other.id === item.id)
      const { input, input_streaming, output, changes } =
        kept?.type === "tool_call" ? kept : ({} as Partial<typeof item>)
      return { ...item, input, input_streaming, output, changes }
    })
    const calls = items.filter((item) => item.type === "tool_call")
    const filesOf = (items: Item[], trimmed?: ReadonlySet<string>) => {
      const views = timelineViewsOf(items, page(vector.full).turns ?? [], false)
      const loadedTurns = views.flatMap((view) =>
        adaptTimelineTurn(view, { text: TEXT, trimmed }).map((message) =>
          legacyTurnOfMessage(message, view.turn?.turn_id ?? null)
        )
      )
      const threadIndexByTurnId = new Map(
        loadedTurns.map((turn, index) => [turn.id, index])
      )
      return buildMessageNavEntries({
        earlier: null,
        earlierUserCount: 0,
        loadedTurns,
        threadIndexByTurnId,
      }).map((entry) => entry.files)
    }
    const whole = filesOf(items)
    expect(whole[0]).toHaveLength(6)
    expect(filesOf(cut, new Set(calls.map((item) => item.id)))).toEqual(whole)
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
