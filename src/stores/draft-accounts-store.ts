import { create } from "zustand"

import type { AgentInstanceId } from "@/lib/agent-contract"

interface DraftAccountsStore {
  /** The account picked for each draft, by its connection key. Kept outside
   *  the view, which may be remounted while the draft is open (a tab dragged
   *  to another group), and for this window only. */
  picks: Readonly<Record<string, AgentInstanceId>>
}

export const useDraftAccountsStore = create<DraftAccountsStore>(() => ({
  picks: {},
}))

export function setDraftAccount(
  contextKey: string,
  account: AgentInstanceId
): void {
  useDraftAccountsStore.setState((state) =>
    state.picks[contextKey] === account
      ? state
      : { picks: { ...state.picks, [contextKey]: account } }
  )
}

/** The draft is gone: closed, or its conversation's row says the account. */
export function dropDraftAccount(contextKey: string): void {
  useDraftAccountsStore.setState((state) => {
    if (!(contextKey in state.picks)) return state
    const picks = { ...state.picks }
    delete picks[contextKey]
    return { picks }
  })
}

/** Test-only: no draft has a pick. */
export function resetDraftAccountsForTest(): void {
  useDraftAccountsStore.setState({ picks: {} })
}
