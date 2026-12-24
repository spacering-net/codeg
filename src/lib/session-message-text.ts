export const sessionMessageHeader =
  /^\[Codeg message from conversation (\d+)(?:; message ([\da-f-]{36})| \([^\r\n]*\) to you, conversation \d+ \([^\r\n]*\))?\]\r?\n\r?\n/
const automaticReplyHeader =
  /^\[Automatic reply from session (\d+)(?:; replying to ([\da-f-]{36}))?\]\r?\n\r?\n/
const legacyResultHeader =
  /^\[Result from conversation (\d+); turn ([\da-f-]{36}); stop_reason ([\w-]+)\]\r?\n\r?\n/
const batchHeader =
  /^\[Codeg delegation results; count (\d+); messages ([\da-f-]{36}(?:, [\da-f-]{36})*)\]\r?\n\r?\n/
const batchItemHeader =
  /^\[Codeg message from conversation (\d+); message ([\da-f-]{36}); bytes (\d+)\]\r?\n\r?\n/

export type SessionMessageAnchor = {
  kind: "send" | "reply"
  messageId: string
}

export type SessionMessageSourceItem = {
  source: string
  text: string
  kind?: "delegation" | "reply"
  messageId?: string
  turnId?: string
  stopReason?: string
  bytes?: number
  anchor?: SessionMessageAnchor
}

/**
 * Split a merged delegation-results prompt (see `dispatch`'s batch path) back
 * into per-row entries. Item bodies are cut by the byte count in each item
 * header, not by the `---` separator, so a child's own text can carry a
 * separator line without mis-splitting. A malformed batch returns `null` and
 * the whole text renders as a plain message.
 */
export function parseSessionMessageBatch(text: string): {
  items: SessionMessageSourceItem[]
} | null {
  text = text.replace(/\r\n/g, "\n")
  const envelope = text.match(batchHeader)
  if (!envelope) return null
  const count = Number(envelope[1])
  const ids = envelope[2]!.split(", ")
  if (
    !Number.isInteger(count) ||
    count < 2 ||
    count > 8 ||
    ids.length !== count ||
    new Set(ids).size !== count
  )
    return null
  const encoder = new TextEncoder()
  const decoder = new TextDecoder("utf-8", { ignoreBOM: true })
  const bytes = encoder.encode(text.slice(envelope[0].length))
  const separator = encoder.encode("\n\n---\n\n")
  const items: SessionMessageSourceItem[] = []
  let offset = 0
  for (let index = 0; index < count; index++) {
    const rest = decoder.decode(bytes.subarray(offset))
    const header = rest.match(batchItemHeader)
    if (!header || header[2] !== ids[index]) return null
    const bodyStart = offset + encoder.encode(header[0]).length
    const bodyLength = Number(header[3])
    const bodyEnd = bodyStart + bodyLength
    if (!Number.isSafeInteger(bodyLength) || bodyEnd > bytes.length) return null
    const payload = bytes.subarray(bodyStart, bodyEnd)
    const body = decoder.decode(payload)
    if (
      !encoder
        .encode(body)
        .every((byte, position) => byte === payload[position])
    )
      return null
    const result = parseSessionMessageText(body)
    items.push({
      ...result,
      source: header[1]!,
      text: result?.text ?? body,
      kind: "delegation",
      messageId: header[2]!,
      bytes: bodyLength,
    })
    offset = bodyEnd
    if (index + 1 < count) {
      const next = bytes.subarray(offset, offset + separator.length)
      if (decoder.decode(next) !== "\n\n---\n\n") return null
      offset += separator.length
    }
  }
  if (offset !== bytes.length) return null
  return { items }
}

/** The message ids a merged batch carries, for jump-to-message matching. */
export function batchMessageIds(text: string): string[] {
  return (
    parseSessionMessageBatch(text)?.items.flatMap(
      (item) => item.messageId ?? []
    ) ?? []
  )
}

export function parseSessionMessageText(
  text: string
): SessionMessageSourceItem | null {
  const source = text.match(sessionMessageHeader)
  const body = text.slice(source?.[0].length ?? 0)
  const reply = body.match(automaticReplyHeader)
  const afterReply = body.slice(reply?.[0].length ?? 0)
  const result = afterReply.match(legacyResultHeader)
  const match = source ?? reply ?? result
  if (!match) return null

  const anchorId = reply ? reply[2] : source?.[2]
  return {
    source: match[1]!,
    text: afterReply
      .slice(result?.[0].length ?? 0)
      .replace(/^(?:[^\S\r\n]*\r?\n)+/, ""),
    ...(reply ? { kind: "reply" } : result ? { kind: "delegation" } : {}),
    ...(source?.[2] && { messageId: source[2] }),
    ...(result && { turnId: result[2], stopReason: result[3] }),
    ...(anchorId && {
      anchor: { kind: reply ? "reply" : "send", messageId: anchorId },
    }),
  }
}
