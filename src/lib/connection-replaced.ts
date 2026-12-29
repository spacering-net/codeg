/**
 * Recognizing the backend's "this conversation goes on at another connection"
 * rejection across transports.
 *
 * A conversation that moves on to another agent gets another connection, and
 * whoever still speaks to the one it left (a send at the very moment of the
 * switch, a window that missed the event) is refused with it. A prompt
 * refused with it was certainly not sent. `AcpError::ConnectionReplaced`
 * serializes to its Display string on Tauri and becomes
 * `AppCommandError.message` on the web path, so — as with
 * `conversation-moved.ts` — it is recognized by a backend-controlled marker,
 * and the conversation is read back out of that same string.
 */

/** Substring of the backend Display string
 *  `the conversation goes on at another connection (conversation <id>)`. */
const CONNECTION_REPLACED_MARKER =
  "the conversation goes on at another connection"
const CONVERSATION_ID_PATTERN =
  /the conversation goes on at another connection \(conversation (\d+)\)/

/** The connection a call named was left by its conversation, which is
 *  `conversationId` when the message named it. */
export class ConnectionReplacedError extends Error {
  constructor(readonly conversationId: number | null) {
    super(CONNECTION_REPLACED_MARKER)
    this.name = "ConnectionReplacedError"
  }
}

function rejectionMessage(err: unknown): string | null {
  if (typeof err === "string") return err
  if (err && typeof err === "object") {
    const message = (err as { message?: unknown }).message
    if (typeof message === "string") return message
  }
  return null
}

/** The `ConnectionReplacedError` `err` stands for, or null when it is some
 *  other failure. */
export function asConnectionReplacedError(
  err: unknown
): ConnectionReplacedError | null {
  if (err instanceof ConnectionReplacedError) return err
  const message = rejectionMessage(err)
  if (message == null || !message.includes(CONNECTION_REPLACED_MARKER)) {
    return null
  }
  const match = CONVERSATION_ID_PATTERN.exec(message)
  return new ConnectionReplacedError(match ? Number(match[1]) : null)
}
