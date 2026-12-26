/**
 * What Codeg itself puts in a prompt when a conversation goes on after its
 * connection stopped working. None of it is the user's: the transcript shows
 * the messages that ask the agent to go on as a divider and leaves the handoff
 * out, live and from the agent's own history.
 *
 * All are fixed on the Rust side (`sources::stops::{CONTINUATION_MESSAGE,
 * RESET_MESSAGE}`, `moves::handoff`), which checks them against the same
 * fixtures (`item.user_message_continuation.json`,
 * `item.user_message_reset.json`) as this file's test.
 */

import type { UserBlock } from "@/lib/agent-contract"

/** Asks the agent to go on with the task on another connection. */
export const CONTINUATION_MESSAGE =
  "The service this conversation was running on can't be used right now, so the conversation now continues on another one. Continue the task from where it stopped. Do not repeat work that is already finished. Keep using the same models as before where they are available, including for subagents."

/** Asks the agent to go on where it was, once that works again. */
export const RESET_MESSAGE =
  "The service can be used again. Continue from where you stopped. Do not repeat work that is already finished."

/** The conversation so far, ahead of a new session's first message. */
const HANDOFF_START =
  "This conversation continues from an earlier session (another account). The conversation so far, for context:"
const HANDOFF_END = "[end of the earlier conversation]"

/** `text` without the handoff it starts with. An earlier handoff can be part
 *  of a later one, so the last end counts. */
function withoutHandoff(text: string): string {
  if (!text.trimStart().startsWith(HANDOFF_START)) return text
  const end = text.lastIndexOf(HANDOFF_END)
  return end < 0 ? text : text.slice(end + HANDOFF_END.length).trimStart()
}

export interface OwnContent {
  /** What the user sent: the same array when all of it is theirs. */
  content: UserBlock[]
  /** The rest asked the agent to go on. */
  continued: boolean
}

/** A user message's content without what Codeg added to it. */
export function ownContentOf(content: UserBlock[]): OwnContent {
  let continued = false
  let changed = false
  const own: UserBlock[] = []
  for (const block of content) {
    if (block.type !== "text") {
      own.push(block)
      continue
    }
    const text = withoutHandoff(block.text)
    if ([CONTINUATION_MESSAGE, RESET_MESSAGE].includes(text.trim())) {
      continued = true
      changed = true
      continue
    }
    if (text === block.text) {
      own.push(block)
      continue
    }
    changed = true
    if (text) own.push({ ...block, text })
  }
  return { content: changed ? own : content, continued }
}
