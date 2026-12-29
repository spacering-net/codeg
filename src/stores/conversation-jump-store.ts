import { create } from "zustand"
import type { ConversationPlace } from "@/lib/api/conversation-search"

/** The message a jump goes to: one the search found, still to be located in
 *  the transcript that is shown, or one whose place there is known. */
export type JumpTarget = { matchId: number } | { place: ConversationPlace }

export interface ConversationJump {
  /** The conversation's database id: a tab that began as a draft goes by a
   *  negative id of its own. */
  conversationId: number
  target: JumpTarget
  /** Tells a jump from the one it replaced. */
  token: number
}

interface ConversationJumpState {
  /** At most one waits: a new one replaces it. */
  jump: ConversationJump | null
  request: (conversationId: number, target: JumpTarget) => void
  /** The view that shows the conversation has it, or it is over. Does nothing
   *  for a jump that was replaced. */
  settle: (token: number) => void
}

/** How long a jump waits for a view to take it, which one does as it comes up.
 *  Left waiting, it would scroll its conversation away under someone who opens
 *  it later for another reason. */
const UNTAKEN_MS = 10_000

let lastToken = 0

export const useConversationJumpStore = create<ConversationJumpState>(
  (set, get) => ({
    jump: null,
    request: (conversationId, target) => {
      const token = ++lastToken
      set({ jump: { conversationId, target, token } })
      setTimeout(() => get().settle(token), UNTAKEN_MS)
    },
    settle: (token) =>
      set((state) => (state.jump?.token === token ? { jump: null } : state)),
  })
)
