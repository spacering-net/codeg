import { describe, expect, it } from "vitest"

import {
  batchMessageIds,
  parseSessionMessageBatch,
  parseSessionMessageText,
} from "./session-message-text"

const bytes = (text: string) => new TextEncoder().encode(text).length

const ID_A = "9bb21579-3854-42d6-8f1e-40410a141227"
const ID_B = "f31ac2d5-27f4-4b39-9a01-2c8d5e7f4a10"

function envelope(ids: string[], items: string[]) {
  return (
    `[Codeg delegation results; count ${ids.length}; messages ${ids.join(", ")}]\n\n` +
    items.join("\n\n---\n\n")
  )
}

function item(conversation: number, id: string, body: string) {
  return `[Codeg message from conversation ${conversation}; message ${id}; bytes ${bytes(body)}]\n\n${body}`
}

describe("parseSessionMessageBatch", () => {
  it("splits a two-result batch by the byte counts", () => {
    const text = envelope(
      [ID_A, ID_B],
      [
        item(10, ID_A, "answer one"),
        item(
          11,
          ID_B,
          "[Result from conversation 11; turn 432cc712-0e53-4257-9536-1fe5fee8943d; stop_reason end_turn]\n\nanswer two"
        ),
      ]
    )
    expect(parseSessionMessageBatch(text)).toMatchObject({
      items: [
        { source: "10", text: "answer one", messageId: ID_A, bytes: 10 },
        {
          source: "11",
          text: "answer two",
          messageId: ID_B,
          kind: "delegation",
          stopReason: "end_turn",
          turnId: "432cc712-0e53-4257-9536-1fe5fee8943d",
        },
      ],
    })
    expect(batchMessageIds(text)).toEqual([ID_A, ID_B])
  })

  it("keeps a separator inside a child's body intact", () => {
    const tricky = "line one\n\n---\n\nline two"
    const text = envelope(
      [ID_A, ID_B],
      [item(10, ID_A, tricky), item(11, ID_B, "plain")]
    )
    expect(parseSessionMessageBatch(text)).toMatchObject({
      items: [
        { source: "10", text: tricky },
        { source: "11", text: "plain" },
      ],
    })
  })

  it("handles multibody text and multibyte characters", () => {
    const tricky = "中文正文 🎉 with emoji"
    const text = envelope(
      [ID_A, ID_B],
      [item(10, ID_A, tricky), item(11, ID_B, "b")]
    )
    expect(parseSessionMessageBatch(text)?.items[0]?.text).toBe(tricky)
    const crlf = envelope(
      [ID_A, ID_B],
      [item(10, ID_A, "一\n二"), item(11, ID_B, "末")]
    ).replace(/\n/g, "\r\n")
    expect(parseSessionMessageBatch(crlf)?.items[0]?.text).toBe("一\n二")
  })

  it("rejects a malformed batch so the text renders plain", () => {
    const single = item(10, ID_A, "x")
    // Count disagrees with the id list.
    expect(
      parseSessionMessageBatch(envelope([ID_A, ID_B], [single]))
    ).toBeNull()
    // Ids out of order versus the envelope.
    const swapped = envelope(
      [ID_A, ID_B],
      [item(10, ID_B, "x"), item(11, ID_A, "y")]
    )
    expect(parseSessionMessageBatch(swapped)).toBeNull()
    expect(batchMessageIds(swapped)).toEqual([])
    // A byte count that cuts mid-body.
    const lying =
      `[Codeg delegation results; count 2; messages ${ID_A}, ${ID_B}]\n\n` +
      `[Codeg message from conversation 10; message ${ID_A}; bytes 999]\n\nshort\n\n---\n\n` +
      item(11, ID_B, "y")
    expect(parseSessionMessageBatch(lying)).toBeNull()
    expect(batchMessageIds(lying)).toEqual([])
    // A single message is not a batch.
    expect(parseSessionMessageBatch(single)).toBeNull()
    expect(batchMessageIds(single)).toEqual([])
  })
})

it("reads reply, result, and navigation IDs from the delivered message", () => {
  const result =
    "[Result from conversation 42; turn 432cc712-0e53-4257-9536-1fe5fee8943d; stop_reason cancelled]\n\nanswer"
  expect(parseSessionMessageText(result)).toMatchObject({
    source: "42",
    kind: "delegation",
    stopReason: "cancelled",
    text: "answer",
  })
  const reply = `[Codeg message from conversation 42; message ${ID_A}]\n\n[Automatic reply from session 42; replying to ${ID_B}]\n\n${result}`
  expect(parseSessionMessageText(reply)).toMatchObject({
    source: "42",
    kind: "reply",
    messageId: ID_A,
    stopReason: "cancelled",
    text: "answer",
    anchor: { kind: "reply", messageId: ID_B },
  })
  expect(
    parseSessionMessageText(
      '[Codeg message from conversation 42 ("Sender") to you, conversation 22 ("Receiver")]\n\n[Automatic reply from session 42]\n\nanswer'
    )
  ).toMatchObject({
    source: "42",
    kind: "reply",
    text: "answer",
  })
})
