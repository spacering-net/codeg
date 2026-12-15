import { create } from "zustand"

export interface ConversationSearchJumpTarget {
  token: number
  conversationId: number
  turnIndex: number
  turnId: string
}

interface ConversationSearchJumpState {
  target: ConversationSearchJumpTarget | null
  requestJump: (params: Omit<ConversationSearchJumpTarget, "token">) => number
  clearJump: (token?: number) => void
}

let nextToken = 1

export const useConversationSearchJumpStore =
  create<ConversationSearchJumpState>((set) => ({
    target: null,
    requestJump: (params) => {
      const token = nextToken++
      set({ target: { ...params, token } })
      return token
    },
    clearJump: (token) =>
      set((state) => {
        if (token == null || state.target?.token === token) {
          return { target: null }
        }
        return state
      }),
  }))
