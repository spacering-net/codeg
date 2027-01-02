// Looks for words in the conversation that is shown, and takes the thread from
// one message that has them to the next. `ConversationFindBar` draws its state.

import type { ItemId } from "@/lib/agent-contract"
import {
  findInConversation,
  type ConversationFindMatch,
} from "@/lib/api/conversation-search"
import { isNotFoundError, toErrorMessage } from "@/lib/app-error"
import type { JumpTarget } from "@/stores/conversation-jump-store"
import { getRuntimeSession } from "@/stores/conversation-runtime/selectors"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime/store"

/** How long the words rest before they are looked for. */
export const FIND_DEBOUNCE_MS = 200

const shownConnection = (conversationId: number): string | null =>
  getRuntimeSession(conversationId)?.transcript?.connectionId ?? null

/**
 * The messages of the transcript `conversationId` shows that have `words`;
 * `rowId` is the row the conversation is stored in.
 */
export async function findInShown(
  conversationId: number,
  rowId: number,
  words: string
): Promise<ConversationFindMatch[]> {
  const connectionId = shownConnection(conversationId)
  try {
    return await findInConversation(rowId, words, connectionId)
  } catch (error) {
    if (connectionId === null || !isNotFoundError(error)) throw error
    // The connection has ended, and what was said on it is still shown. The
    // history takes its place, as when a page of it can't be read any more.
    await useConversationRuntimeStore
      .getState()
      .actions.loadTranscript(conversationId)
    const now = shownConnection(conversationId)
    if (now === connectionId) throw error
    return findInConversation(rowId, words, now)
  }
}

export interface FindAnswer {
  /** The words it is for. */
  words: string
  /** The messages that have them, oldest first; null when they could not be
   *  looked for. */
  matches: readonly ConversationFindMatch[] | null
  /** The one the thread was taken to, by its index; -1 for none of them. */
  at: number
}

export interface FindState {
  /** What is looked for. The last answer stands until this has its own. */
  words: string
  answer: FindAnswer | null
}

const IDLE: FindState = { words: "", answer: null }

export class ConversationFinder {
  private readonly find: (words: string) => Promise<ConversationFindMatch[]>
  private readonly goTo: (target: JumpTarget) => () => void
  private state = IDLE
  private readonly listeners = new Set<() => void>()
  private resting: ReturnType<typeof setTimeout> | null = null
  /** The request that is out: no other's answer counts. */
  private request: object | null = null
  /** Someone waits for the answer, to be taken to a message. Nobody does when
   *  the conversation went on, and the words are looked for again. */
  private wanted = false
  /** The message the thread was taken to last. */
  private itemId: ItemId | null = null
  /** Leaves the thread where it is if it hasn't come to that message yet. */
  private leave = () => {}

  /** `goTo` returns what gives the jump up while it is on its way. */
  constructor(
    find: (words: string) => Promise<ConversationFindMatch[]>,
    goTo: (target: JumpTarget) => () => void
  ) {
    this.find = find
    this.goTo = goTo
  }

  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  readonly read = (): FindState => this.state

  /** Look for `words` once they rest. */
  look(words: string): void {
    if (words === this.state.words) return
    if (words === "") {
      this.stop()
      return
    }
    this.drop()
    this.wanted = true
    this.set({ ...this.state, words })
    this.resting = setTimeout(() => this.ask(), FIND_DEBOUNCE_MS)
  }

  /** The conversation is not what it was: look again. The reader stays where
   *  they are. */
  refresh(): void {
    // Words that still rest are looked for in what it is by then.
    if (this.state.words === "" || this.resting !== null) return
    this.ask()
  }

  /** To the next message that has the words, or the one before, around the
   *  ends. With no such message known, look for one now. */
  step(by: 1 | -1): void {
    const { words, answer } = this.state
    if (words === "") return
    const matches = answer?.words === words ? answer.matches : null
    if (answer && matches && matches.length > 0) {
      const { length } = matches
      this.go(
        words,
        matches,
        answer.at < 0 ? length - 1 : (answer.at + by + length) % length
      )
      return
    }
    this.wanted = true
    if (this.request === null) this.ask()
  }

  /** Forget the words, and whatever is still out for them. */
  stop(): void {
    this.drop()
    this.leave()
    this.wanted = false
    this.itemId = null
    this.set(IDLE)
  }

  private drop(): void {
    if (this.resting !== null) clearTimeout(this.resting)
    this.resting = null
    this.request = null
  }

  private ask(): void {
    this.drop()
    const { words, answer } = this.state
    // Trying again: that it failed is no longer what there is to say.
    if (answer?.matches === null) this.set({ words, answer: null })
    const request = {}
    this.request = request
    this.find(words).then(
      (matches) => {
        if (this.request === request) this.take(words, matches)
      },
      (error: unknown) => {
        if (this.request !== request) return
        console.warn("[ConversationFinder]", toErrorMessage(error))
        this.request = null
        this.set({ words, answer: { words, matches: null, at: -1 } })
      }
    )
  }

  /** The thread stays at the message it was taken to if that has the words.
   *  Else it goes to the last one, as a conversation is read from its end. */
  private take(words: string, matches: readonly ConversationFindMatch[]): void {
    const { wanted } = this
    this.request = null
    this.wanted = false
    const at = matches.findIndex(({ place }) => place.item_id === this.itemId)
    if (at < 0 && wanted && matches.length > 0) {
      this.go(words, matches, matches.length - 1)
    } else {
      if (at < 0) this.leave()
      this.set({ words, answer: { words, matches, at } })
    }
  }

  private go(
    words: string,
    matches: readonly ConversationFindMatch[],
    at: number
  ): void {
    const { place } = matches[at]
    this.itemId = place.item_id
    this.set({ words, answer: { words, matches, at } })
    this.leave = this.goTo({ place })
  }

  private set(state: FindState): void {
    if (state === this.state) return
    this.state = state
    for (const listener of this.listeners) listener()
  }
}
