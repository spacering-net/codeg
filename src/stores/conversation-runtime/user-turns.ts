// User-turn identity: content keys, prompt marks, rewrites, extensions.

import type { InstanceId } from "@/lib/extensions/types.gen"
import type { ContentBlock, MessageTurn } from "@/lib/types"
import type {
  ConversationRuntimeSession,
  PromptRewriteRecord,
  ViewerUserTurnMarks,
  PromptExtensionMark,
} from "@/stores/conversation-runtime/shape"

/**
 * Content signature of a USER turn's blocks: tells whether a rewrite's display
 * copy differs from the copy shown. Ids and timestamps are excluded; the
 * encoding is JSON, so block boundaries can't collide.
 */
export function userTurnContentKey(turn: MessageTurn): string {
  return JSON.stringify(
    turn.blocks.map((b) => {
      switch (b.type) {
        case "text":
          return { t: b.text }
        case "image":
          return { i: b.mime_type, d: b.data }
        default:
          return b
      }
    })
  )
}

export function sameInstanceIds(
  a: readonly InstanceId[],
  b: readonly InstanceId[]
): boolean {
  return a.length === b.length && a.every((id, i) => id === b[i])
}

/**
 * `session` with the extension traces of prompt `messageId` recorded; the
 * very same object when they add nothing (so an echo repeated changes
 * nothing).
 */
export function withPromptMarks(
  session: ConversationRuntimeSession,
  messageId: string,
  marks: ViewerUserTurnMarks | undefined
): ConversationRuntimeSession {
  if (!marks) return session
  let next = session
  const sentBy = marks.sentBy
  if (sentBy && session.promptSenders?.get(messageId) !== sentBy) {
    const senders = new Map<string, InstanceId>(session.promptSenders ?? [])
    senders.set(messageId, sentBy)
    next = { ...next, promptSenders: senders }
  }
  const rewrite = marks.rewrite
  if (rewrite) {
    if (session.promptSendIds?.get(messageId) !== rewrite.sendId) {
      const sendIds = new Map<string, string>(session.promptSendIds ?? [])
      sendIds.set(messageId, rewrite.sendId)
      next = { ...next, promptSendIds: sendIds }
    }
    const known = session.promptRewrites?.get(rewrite.sendId)
    if (!known || !sameInstanceIds(known.extensions, rewrite.extensions)) {
      const rewrites = new Map<string, PromptRewriteRecord>(
        session.promptRewrites ?? []
      )
      rewrites.set(rewrite.sendId, {
        ...known,
        extensions: rewrite.extensions,
      })
      next = { ...next, promptRewrites: rewrites }
    }
  }
  return next
}

/**
 * Show `blocks` (a rewritten prompt's approved display copy) in place of the
 * optimistic copy of user turn `id` (plan deltas D46). Only the copy this
 * client holds: the transcript's `user_message` already is what the agent
 * got. The very same object when nothing differs.
 */
export function withRewrittenUserTurn(
  session: ConversationRuntimeSession,
  id: string,
  blocks: ContentBlock[]
): ConversationRuntimeSession {
  const key = userTurnContentKey({ id, role: "user", blocks, timestamp: "" })
  const swap = (turns: MessageTurn[]): MessageTurn[] => {
    let changed = false
    const next = turns.map((turn) => {
      if (turn.id !== id || turn.role !== "user") return turn
      if (userTurnContentKey(turn) === key) return turn
      changed = true
      return { ...turn, blocks }
    })
    return changed ? next : turns
  }
  const optimisticTurns = swap(session.optimisticTurns)
  if (optimisticTurns === session.optimisticTurns) return session
  return { ...session, optimisticTurns }
}

/** What the copies of the user turn `turnId` held by a runtime session say
 *  about extensions: the conversation row's copy (what the history kept —
 *  its send id, appended text) first, then the optimistic one. */
export function userTurnExtensionFieldsOf(
  session:
    | Pick<ConversationRuntimeSession, "detail" | "optimisticTurns">
    | null
    | undefined,
  turnId: string
): {
  sendId: string | null
  appended: MessageTurn["extension_appended"]
} {
  if (!session) return { sendId: null, appended: undefined }
  const isIt = (turn: MessageTurn) => turn.id === turnId && turn.role === "user"
  const copies = [
    session.detail?.turns.find(isIt),
    session.optimisticTurns.find(isIt),
  ]
  let sendId: string | null = null
  let appended: MessageTurn["extension_appended"] = undefined
  for (const turn of copies) {
    if (!turn) continue
    sendId ??= turn.send_id ?? null
    if (!appended?.length && turn.extension_appended?.length) {
      appended = turn.extension_appended
    }
  }
  return { sendId, appended }
}

/**
 * The extension traces of a user turn: the extension that sent it (live
 * only), and the extensions that rewrote it — by the send id the reloaded
 * turn carries, else by the one its live echo named. A rewrite whose
 * extensions are not known (an original Codeg cannot find) shows no mark.
 * `null` when there is nothing to show.
 */
export function promptExtensionMarkOf(
  session:
    | Pick<
        ConversationRuntimeSession,
        "promptSenders" | "promptSendIds" | "promptRewrites"
      >
    | null
    | undefined,
  turn: Pick<MessageTurn, "id" | "send_id">
): PromptExtensionMark | null {
  if (!session) return null
  const sentBy = session.promptSenders?.get(turn.id) ?? null
  const sendId = turn.send_id ?? session.promptSendIds?.get(turn.id) ?? null
  const record = sendId ? session.promptRewrites?.get(sendId) : undefined
  const rewrittenBy =
    record && record.extensions.length > 0 ? record.extensions : null
  if (!sentBy && !rewrittenBy) return null
  return {
    sentBy,
    rewrittenBy,
    sendId: rewrittenBy ? sendId : null,
    original: rewrittenBy ? record?.original : undefined,
  }
}
