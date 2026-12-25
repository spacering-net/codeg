import { readFileSync } from "node:fs"
import { resolve } from "node:path"

import { describe, expect, it } from "vitest"

import { parseItem, type Item, type UserBlock } from "@/lib/agent-contract"
import type { TimelineTurnView } from "@/stores/conversation-runtime/shape"

import { adaptTimelineTurn, type AdaptContext } from "./ai-elements-adapter"
import { CONTINUATION_MESSAGE, ownContentOf } from "./relay-messages"
import { userTurnsOfTimeline } from "./timeline-turns"

/** The texts as the Rust side writes them: its tests check them against the
 *  same file. */
const FIXTURE = resolve(
  process.cwd(),
  "src-tauri/crates/codeg-protocol/tests/fixtures/agent-contract/item.user_message_continuation.json"
)

type UserMessage = Extract<Item, { type: "user_message" }>

function fixture(): UserMessage {
  const item = parseItem(JSON.parse(readFileSync(FIXTURE, "utf8")))
  if (item?.type !== "user_message") throw new Error("not a user message")
  return item
}

function text(value: string): UserBlock {
  return { type: "text", text: value }
}

function textOf(block: UserBlock | undefined): string {
  if (block?.type !== "text") throw new Error("not a text")
  return block.text
}

const HANDOFF = textOf(fixture().content[0])

const PICTURE: UserBlock = {
  type: "image",
  data: "iVBORw0KGgo=",
  mime_type: "image/png",
}

const CTX: AdaptContext = {
  text: {
    attachedResources: "Attached resources",
    toolCallFailed: "Tool failed",
    pageHandoffName: () => "Page",
  },
}

function view(content: UserBlock[]): TimelineTurnView {
  const item: UserMessage = { ...fixture(), content }
  return { key: "turn-6", turn: null, items: [item], live: false }
}

const adapt = (content: UserBlock[]) => adaptTimelineTurn(view(content), CTX)

const turns = (content: UserBlock[]) => userTurnsOfTimeline([view(content)])

describe("ownContentOf", () => {
  it("knows both of the texts the backend writes", () => {
    const { content } = fixture()
    expect(textOf(content[1])).toBe(CONTINUATION_MESSAGE)
    expect(ownContentOf(content)).toEqual({ content: [], continued: true })
  })

  it("keeps the user's message after a handoff, in one text or two", () => {
    for (const content of [
      [text(HANDOFF), text("and now the tests")],
      [text(`${HANDOFF}\n\nand now the tests`)],
    ]) {
      expect(ownContentOf(content)).toEqual({
        content: [text("and now the tests")],
        continued: false,
      })
    }
  })

  it("leaves out a handoff that holds an earlier one", () => {
    const twice = HANDOFF.replace("Fix the build", `${HANDOFF}\n\nFix it`)
    expect(ownContentOf([text(`${twice}\n\ngo on`)]).content).toEqual([
      text("go on"),
    ])
  })

  it("leaves everything else alone, a quote of either included", () => {
    const content = [
      text(`What does "${CONTINUATION_MESSAGE}" mean?`),
      text(`Codeg wrote: ${HANDOFF}`),
      PICTURE,
    ]
    const own = ownContentOf(content)
    expect(own.content).toBe(content)
    expect(own.continued).toBe(false)
  })
})

describe("a message Codeg sent to go on under another account", () => {
  it("is a divider, and not one of the user's messages", () => {
    const messages = adapt([text(CONTINUATION_MESSAGE)])
    expect(messages.map((m) => [m.role, m.content])).toEqual([
      ["system", [{ type: "continuation" }]],
    ])
    expect(turns([text(CONTINUATION_MESSAGE)])).toEqual([])
  })

  it("is the user's message again when there is one behind the handoff", () => {
    const content = [text(HANDOFF), text("and now the tests")]
    const [message] = adapt(content)
    expect(message?.role).toBe("user")
    expect(message?.content).toEqual([
      { type: "text", text: "and now the tests" },
    ])
    expect(turns(content).map((turn) => turn.blocks)).toEqual([
      [{ type: "text", text: "and now the tests" }],
    ])
  })

  it("keeps the picture of a message that had no text", () => {
    const [message] = adapt([PICTURE, text(CONTINUATION_MESSAGE)])
    expect(message?.role).toBe("user")
    expect(message?.content).toEqual([])
    expect(message?.userImages).toHaveLength(1)
  })
})
