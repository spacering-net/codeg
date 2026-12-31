/**
 * Adapted messages read back as `MessageTurn`s, for the readers that still
 * take turns: the reply's changed-files card (`extractReplyFileChanges`), the
 * message navigator, the composer's prompt history, the fork and retry
 * affordances. The transcript itself renders from items; this is a projection
 * of what was rendered, never a second source.
 *
 * Each projected turn is cached on its message, so an unchanged message keeps
 * the same turn object (and the readers' memos hold).
 */

import { agentToolOf } from "@/lib/agent-tools"
import { isAgentDelivery } from "@/lib/agent-messages"
import { noteToolUseChanges } from "@/lib/session-files"
import { lastUserPrompt } from "@/lib/session-failures"
import type {
  AgentType,
  ContentBlock,
  MessageTurn,
  PromptDraft,
} from "@/lib/types"
import type { Item, TranscriptPage, TurnId } from "@/lib/agent-contract"
import type { TimelineTurnView } from "@/stores/conversation-runtime/shape"
import {
  adaptTimelineTurn,
  type AdaptedContentPart,
  type AdaptedMessage,
  type AdaptedToolCallPart,
  type AdapterMessageText,
} from "./ai-elements-adapter"
import { ownContentOf } from "./relay-messages"

function toolBlocks(part: AdaptedToolCallPart): ContentBlock[] {
  const use: Extract<ContentBlock, { type: "tool_use" }> = {
    type: "tool_use",
    tool_use_id: part.toolCallId,
    // Behind its server, as a reader of names alone knows it by.
    tool_name: agentToolOf(part)
      ? `mcp__codeg-mcp__${part.toolName}`
      : part.toolName,
    input_preview: part.input,
    status: part.toolStatus ?? null,
    meta: part.meta ?? null,
  }
  // The call's structured edits, for the changed-files readers: the block
  // has no field for them (`noteToolUseChanges`).
  if (part.changes) noteToolUseChanges(use, part.changes)
  const blocks: ContentBlock[] = [use]
  if (part.state === "output-available" || part.state === "output-error") {
    blocks.push({
      type: "tool_result",
      tool_use_id: part.toolCallId,
      output_preview: part.output ?? part.errorText ?? null,
      is_error: part.state === "output-error",
      agent_stats: part.agentStats ?? null,
      exit_code: part.exitCode ?? null,
      agent_transcript: part.agentTranscript ?? null,
    })
  }
  return blocks
}

function pushPartBlocks(part: AdaptedContentPart, out: ContentBlock[]): void {
  switch (part.type) {
    case "text":
      out.push({ type: "text", text: part.text })
      return
    case "reasoning":
      out.push({ type: "thinking", text: part.content })
      return
    case "tool-call":
      out.push(...toolBlocks(part))
      return
    case "delegation-status-group":
    case "background-task-group":
      for (const poll of part.polls) out.push(...toolBlocks(poll))
      return
    case "goal-run":
      out.push(...toolBlocks(part.start))
      for (const item of part.items) pushPartBlocks(item, out)
      if (part.end) out.push(...toolBlocks(part.end))
      return
    case "plan":
      out.push({ type: "plan", entries: part.entries })
      return
    case "turn-error":
      out.push({ type: "turn_error", message: part.message })
      return
    case "generated-image":
      out.push({
        type: "image_generation",
        revised_prompt: part.revisedPrompt,
        image: part.image
          ? {
              data: part.image.data,
              mime_type: part.image.mime_type,
              uri: part.image.uri ?? null,
            }
          : null,
        status: part.status,
        label: part.label ?? null,
        output_text: part.outputText ?? null,
      })
      return
    case "proposed-plan":
      out.push({ type: "text", text: part.markdown })
      return
    case "notice":
      out.push({ type: "text", text: part.text })
      return
    case "tool-result":
    case "segment-boundary":
    case "continuation":
    case "agent-messages":
      return
  }
}

const turnCache = new WeakMap<
  AdaptedMessage,
  { turnId: string | null; turn: MessageTurn }
>()

/**
 * One adapted message as a turn: its parts as blocks (a user message's
 * pictures included), its id, role and time, and the logical turn it belongs
 * to as `source_turn_id`. A user message carries no `agent_message_id`: the
 * transcript does not name a rewind point.
 */
export function legacyTurnOfMessage(
  message: AdaptedMessage,
  turnId: string | null
): MessageTurn {
  const cached = turnCache.get(message)
  if (cached && cached.turnId === turnId) return cached.turn
  const blocks: ContentBlock[] = []
  for (const part of message.content) pushPartBlocks(part, blocks)
  for (const image of message.userImages ?? []) {
    blocks.push({
      type: "image",
      data: image.data,
      mime_type: image.mime_type,
      uri: image.uri ?? null,
    })
  }
  const turn: MessageTurn = {
    id: message.id,
    role: message.role === "tool" ? "assistant" : message.role,
    blocks,
    timestamp: message.timestamp,
    source_turn_id: turnId,
  }
  turnCache.set(message, { turnId, turn })
  return turn
}

type UserMessageItem = Extract<Item, { type: "user_message" }>

const userTurnCache = new WeakMap<
  UserMessageItem,
  { turnId: string | null; turn: MessageTurn }
>()

/** `null` for a message Codeg sent itself (`ownContentOf`), and for one of
 *  another agent's. */
function userTurnOfItem(
  item: UserMessageItem,
  turnId: string | null
): MessageTurn | null {
  if (isAgentDelivery(item)) return null
  const cached = userTurnCache.get(item)
  if (cached && cached.turnId === turnId) return cached.turn
  const { content } = ownContentOf(item.content)
  if (content.length === 0 && item.content.length > 0) return null
  const blocks: ContentBlock[] = content.map((block) =>
    block.type === "text"
      ? { type: "text", text: block.text }
      : {
          type: "image",
          data: block.data,
          mime_type: block.mime_type,
          uri: block.uri ?? null,
        }
  )
  const turn: MessageTurn = {
    id: item.id,
    role: "user",
    blocks,
    timestamp: item.at ?? "",
    source_turn_id: turnId,
  }
  userTurnCache.set(item, { turnId, turn })
  return turn
}

/**
 * The user messages of a set of views as turns, as they were sent: their
 * text and pictures, unadapted. What the composer's prompt history, a retry
 * and an edit read — none of them needs the reply.
 */
export function userTurnsOfTimeline(
  views: readonly TimelineTurnView[]
): MessageTurn[] {
  const out: MessageTurn[] = []
  for (const view of views) {
    const turnId = view.turn?.turn_id ?? null
    for (const item of view.items) {
      if (item.type !== "user_message" || item.status === "retracted") continue
      if (item.parent_id) continue
      const turn = userTurnOfItem(item, turnId)
      if (turn) out.push(turn)
    }
  }
  return out
}

/**
 * The id the last of those messages was sent under (`clientMessageId`), by
 * which whoever sent it knows it again; `undefined` for one typed elsewhere.
 */
export function lastPromptIdOf(
  views: readonly TimelineTurnView[]
): string | undefined {
  let last: UserMessageItem | undefined
  for (const view of views) {
    const turnId = view.turn?.turn_id ?? null
    for (const item of view.items) {
      if (item.type !== "user_message" || item.status === "retracted") continue
      if (!item.parent_id && userTurnOfItem(item, turnId)) last = item
    }
  }
  return last?.op_id
}

/** A turn can begin with no message of the user's: a late answer to a Codex
 * question, or another agent's message. If that turn fails, the previous
 * prompt (even the composer's cached draft) belongs to a different task. Only
 * a real follow-up makes that turn retryable. */
export function retryPromptOf(
  agent: AgentType,
  views: readonly TimelineTurnView[],
  sent: { id: string; draft: PromptDraft } | null,
  detail: MessageTurn[] | undefined
): PromptDraft | null {
  const last = views[views.length - 1]
  if (
    last?.turn?.stop_reason === "error" &&
    ((agent === "codex" && last.turn.origin === "agent") ||
      last.items.some(isAgentDelivery)) &&
    userTurnsOfTimeline([last]).length === 0
  ) {
    return null
  }
  if (sent && sent.id === lastPromptIdOf(views)) return sent.draft
  return lastUserPrompt(userTurnsOfTimeline(views)) ?? lastUserPrompt(detail)
}

/** The history above a loaded window, as the message navigator reads it. */
export interface EarlierTurns {
  /** Its messages as turns, in order. */
  turns: readonly MessageTurn[]
  /** The transcript turn each message belongs to, counted from the
   *  conversation's first: what paging it in needs. */
  turnIndexById: ReadonlyMap<string, number>
}

/**
 * A page from the conversation's first turn (the backend's outline) as the
 * messages the transcript would draw of it: the same adapter, so the same
 * ids, labels and tool names as once it is loaded.
 */
export function earlierTurnsOf(
  outline: TranscriptPage,
  text: AdapterMessageText
): EarlierTurns {
  const itemsByTurn = new Map<TurnId, Item[]>()
  for (const item of outline.items ?? []) {
    if (!item.turn_id) continue
    const list = itemsByTurn.get(item.turn_id)
    if (list) list.push(item)
    else itemsByTurn.set(item.turn_id, [item])
  }
  const turns: MessageTurn[] = []
  const turnIndexById = new Map<string, number>()
  outline.turns?.forEach((turn, index) => {
    const items = itemsByTurn.get(turn.turn_id)
    if (!items) return
    const view = { key: turn.turn_id, turn, items, live: false }
    for (const message of adaptTimelineTurn(view, { text })) {
      turns.push(legacyTurnOfMessage(message, turn.turn_id))
      turnIndexById.set(message.id, index)
    }
  })
  return { turns, turnIndexById }
}
