import { readFileSync } from "node:fs"
import { resolve } from "node:path"

import { describe, expect, it } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import { parseItem, type Item, type UserBlock } from "@/lib/agent-contract"
import type { TimelineTurnView } from "@/stores/conversation-runtime/shape"

import { adaptTimelineTurn, type AdaptContext } from "./ai-elements-adapter"
import {
  carriesHandoff,
  CONTINUATION_MESSAGE,
  ownContentOf,
  RESET_MESSAGE,
} from "./relay-messages"
import { userTurnsOfTimeline } from "./timeline-turns"

/** The texts as the Rust side writes them: its tests check them against the
 *  same file. */
const FIXTURES = resolve(
  process.cwd(),
  "src-tauri/crates/codeg-protocol/tests/fixtures/agent-contract"
)

type UserMessage = Extract<Item, { type: "user_message" }>

function fixture(name = "continuation"): UserMessage {
  const path = resolve(FIXTURES, `item.user_message_${name}.json`)
  const item = parseItem(JSON.parse(readFileSync(path, "utf8")))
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

/** As an agent is told that takes over from another one, and one that comes
 *  back to its own session. */
const FROM_ANOTHER_AGENT = [
  "This conversation continues from an earlier session (with another agent: Claude Code). This is a record, not a new request; decisions and limits agreed with the user in it still apply. The conversation so far, for context:",
  "This conversation continues from an earlier session (with other agents: Claude Code, Pi). This is a record, not a new request; decisions and limits agreed with the user in it still apply. What happened since your last message here, for context:",
].map(
  (header) =>
    `${header}\n\nUser: Fix the build\n\nAssistant: On it.\n\n[end of the earlier conversation]`
)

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

  it("knows the message sent once a usage limit has reset", () => {
    const { content } = fixture("reset")
    expect(content).toEqual([text(RESET_MESSAGE)])
    expect(ownContentOf(content)).toEqual({ content: [], continued: true })
  })

  it("knows the message sent after a restart, whatever was lost", () => {
    for (const name of ["restart", "restart_work"]) {
      const { content } = fixture(name)
      expect(ownContentOf(content)).toEqual({ content: [], continued: true })
      expect(ownContentOf([text(HANDOFF), ...content]).continued).toBe(true)
    }
  })

  it("leaves the user's own Continue theirs", () => {
    const { message, messageTasks } = enMessages.Folder.chat.cutOffTurn
    for (const own of [message, messageTasks]) {
      expect(ownContentOf([text(own)])).toEqual({
        content: [text(own)],
        continued: false,
      })
    }
  })

  it("keeps the user's message after a handoff, in one text or two", () => {
    for (const handoff of [HANDOFF, ...FROM_ANOTHER_AGENT]) {
      for (const content of [
        [text(handoff), text("and now the tests")],
        [text(`${handoff}\n\nand now the tests`)],
      ]) {
        expect(ownContentOf(content)).toEqual({
          content: [text("and now the tests")],
          continued: false,
        })
      }
    }
  })

  it("leaves out a handoff that holds an earlier one", () => {
    for (const earlier of [HANDOFF, ...FROM_ANOTHER_AGENT]) {
      const twice = FROM_ANOTHER_AGENT[0].replace(
        "Fix the build",
        `${earlier}\n\nFix it`
      )
      expect(ownContentOf([text(`${twice}\n\ngo on`)]).content).toEqual([
        text("go on"),
      ])
    }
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

describe("carriesHandoff", () => {
  it("tells a message with the conversation so far from any other", () => {
    expect(carriesHandoff([text(HANDOFF), text("go on")])).toBe(true)
    expect(carriesHandoff([PICTURE, text(`${HANDOFF}\n\ngo on`)])).toBe(true)
    expect(carriesHandoff([text("go on"), PICTURE])).toBe(false)
    expect(carriesHandoff([text(`Codeg wrote: ${HANDOFF}`)])).toBe(false)
  })

  it("knows one from another agent, too", () => {
    const handoff =
      "This conversation continues from an earlier session (with another agent: Codex). This is a record.\n[end of the earlier conversation]"
    const content = [text(`${handoff}\n\ngo on`)]
    expect(carriesHandoff(content)).toBe(true)
    expect(ownContentOf(content).content).toEqual([text("go on")])
  })
})

describe("a message Codeg sent to go on", () => {
  it("is a divider, and not one of the user's messages", () => {
    for (const content of [
      [text(CONTINUATION_MESSAGE)],
      [text(RESET_MESSAGE)],
      fixture("restart").content,
      fixture("restart_work").content,
    ]) {
      const messages = adapt(content)
      expect(messages.map((m) => [m.role, m.content])).toEqual([
        ["system", [{ type: "continuation" }]],
      ])
      expect(turns(content)).toEqual([])
    }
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
