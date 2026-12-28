"use client"

import { getActiveRemoteConnectionId } from "@/lib/transport"
import type { MessageTurn, PromptInputBlock } from "@/lib/types"

// Edited messages whose record in the agent's transcript has not been seen yet.
//
// "Edit and resend" cuts the agent's session back before the original message
// and then sends the edited one, and only the agent writes that down. Stopped
// early enough, it never does (Claude Code records a prompt only once its
// hooks have run), and a cut cannot be taken back: the original is gone from
// the conversation and the edited text exists nowhere but on this screen.
// So the text is kept here until the transcript holds it, across a closed tab
// and a restart; when it turns out it never will, it goes back into the
// composer (`useUnrecordedEdits`).

/** The user message right before the edited one: where to look from. */
export interface EditAnchor {
  /** Its item id. An agent whose history names its messages otherwise than
   *  its live session is looked up by the text. */
  itemId: string
  text: string
}

export interface SentEdit {
  /** The edited prompt's client message id (its bubble's turn id). */
  id: string
  conversationId: number
  /** The backend `conversationId` belongs to: desktop windows onto different
   *  servers share one localStorage. `null` is the local one. */
  remoteId: number | null
  blocks: PromptInputBlock[]
  /** The item id of the message the edit replaces. */
  replacedItemId: string
  /** `null` when no message before the edited one was loaded. */
  anchor: EditAnchor | null
  sentAt: number
  /** What went out in place of `blocks`' text, when an extension rewrote it. */
  sentText?: string
}

const STORAGE_PREFIX = "codeg:sent-edit:v1:"

/** Entries of conversations nobody opened again (deleted ones, say). */
const MAX_AGE_MS = 30 * 24 * 60 * 60 * 1000

/** The largest entry stored with its images: they share one small quota with
 *  every draft and preference. A bigger one is stored as text. */
const MAX_STORED_CHARS = 1_500_000

/** This window's own copies: whole, whatever storage took of them. */
const inMemory = new Map<string, { edit: SentEdit; stored: boolean }>()

function store(edit: SentEdit): boolean {
  if (typeof window === "undefined") return false
  const textOnly = {
    ...edit,
    blocks: edit.blocks.filter((block) => block.type === "text"),
  }
  for (const kept of [edit, textOnly]) {
    const payload = JSON.stringify(kept)
    if (kept === edit && payload.length > MAX_STORED_CHARS) continue
    try {
      localStorage.setItem(STORAGE_PREFIX + edit.id, payload)
      return true
    } catch {
      // Over the quota: the text alone may still fit.
    }
  }
  return false
}

function readStored(id: string): SentEdit | null {
  if (typeof window === "undefined") return null
  try {
    const raw = localStorage.getItem(STORAGE_PREFIX + id)
    if (!raw) return null
    const edit = JSON.parse(raw) as Partial<SentEdit> | null
    return edit &&
      edit.id === id &&
      typeof edit.conversationId === "number" &&
      typeof edit.sentAt === "number" &&
      Array.isArray(edit.blocks)
      ? (edit as SentEdit)
      : null
  } catch {
    return null
  }
}

function removeStored(id: string): void {
  if (typeof window === "undefined") return
  try {
    localStorage.removeItem(STORAGE_PREFIX + id)
  } catch {
    /* ignore storage access failures */
  }
}

function storedIds(): string[] {
  if (typeof window === "undefined") return []
  try {
    return Array.from({ length: localStorage.length }, (_, i) =>
      localStorage.key(i)
    ).flatMap((key) =>
      key?.startsWith(STORAGE_PREFIX) ? [key.slice(STORAGE_PREFIX.length)] : []
    )
  } catch {
    return []
  }
}

/** This window's copy, unless another window has settled the edit since. */
function resolve(id: string): SentEdit | null {
  const held = inMemory.get(id)
  if (!held) return readStored(id)
  if (held.stored && !readStored(id)) {
    inMemory.delete(id)
    return null
  }
  return held.edit
}

function put(edit: SentEdit): void {
  inMemory.set(edit.id, { edit, stored: store(edit) })
}

/** Keep an edited message until its record is seen. Called before the send:
 *  the cut it asks for may outlive this window. */
export function rememberSentEdit(
  edit: Omit<SentEdit, "remoteId" | "sentAt" | "sentText">
): void {
  put({
    ...edit,
    remoteId: getActiveRemoteConnectionId(),
    sentAt: Date.now(),
  })
}

/** The edit is safe elsewhere: on disk, or still in its editor. */
export function forgetSentEdit(id: string): void {
  inMemory.delete(id)
  removeStored(id)
}

/** Remove the edit and get it, to hand it back. `null` when another window
 *  did so first: only one may. */
export function takeSentEdit(id: string): SentEdit | null {
  const edit = resolve(id)
  forgetSentEdit(id)
  return edit
}

/** The edits still kept for a conversation, oldest first. */
export function sentEditsOf(conversationId: number): SentEdit[] {
  const remoteId = getActiveRemoteConnectionId()
  const edits: SentEdit[] = []
  for (const id of new Set([...inMemory.keys(), ...storedIds()])) {
    const edit = resolve(id)
    if (!edit) continue
    if (Date.now() - edit.sentAt > MAX_AGE_MS) forgetSentEdit(id)
    else if (
      edit.conversationId === conversationId &&
      (edit.remoteId ?? null) === remoteId
    )
      edits.push(edit)
  }
  return edits.sort((a, b) => a.sentAt - b.sentAt)
}

/** An extension rewrote the prompt `id` on its way out: that text is what the
 *  transcript will hold. Does nothing for a prompt that is no edit. */
export function noteSentText(id: string, sentText: string): void {
  const edit = resolve(id)
  if (edit) put({ ...edit, sentText })
}

/** A user message's text as two readings of it compare. */
export function userTurnText(turn: Pick<MessageTurn, "blocks">): string {
  return turn.blocks
    .flatMap((block) => (block.type === "text" ? [block.text] : []))
    .join("\n")
    .replace(/\s+/g, " ")
    .trim()
}

function textOf(edit: SentEdit): string {
  return userTurnText({ blocks: edit.blocks as MessageTurn["blocks"] })
}

/**
 * Whether the agent's history, whose newest user messages are `prompts`, holds
 * the edited message: one after the anchor reads like it. A prompt that reads
 * otherwise is no evidence — another client may have carried the conversation
 * on — and neither is a message still there that the edit was to replace,
 * which only says the cut was never made. Where the anchor is not in sight,
 * only the newest prompt is compared: an earlier one may read the same. In
 * doubt the answer is no: a message handed back though it was recorded is
 * plain to see, one dropped though it was not is gone.
 */
export function historyHoldsEdit(
  prompts: readonly MessageTurn[],
  edit: SentEdit
): boolean {
  const { anchor } = edit
  let at = -1
  if (anchor) {
    at = prompts.map((prompt) => prompt.id).lastIndexOf(anchor.itemId)
    if (at === -1) at = prompts.map(userTurnText).lastIndexOf(anchor.text)
  }
  const texts = [textOf(edit), edit.sentText]
  return (at === -1 ? prompts.slice(-1) : prompts.slice(at + 1)).some(
    (prompt) =>
      prompt.id !== edit.replacedItemId && texts.includes(userTurnText(prompt))
  )
}

/** Test seam: forget this window's copies, as a restart does. */
export function resetSentEditsMemoryForTests(): void {
  inMemory.clear()
}
