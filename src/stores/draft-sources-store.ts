import { create } from "zustand"

import type { AgentInstanceId } from "@/lib/agent-contract"

interface DraftSourcesStore {
  /** The source picked by hand for each draft, by its connection key; one
   *  without a pick starts on what the rules pick. Kept outside the view,
   *  which may be remounted while the draft is open (a tab dragged to another
   *  group). A tab's is stored with it (`persistGroupState`). */
  picks: Readonly<Record<string, AgentInstanceId>>
}

export const useDraftSourcesStore = create<DraftSourcesStore>(() => ({
  picks: {},
}))

export function setDraftSource(
  contextKey: string,
  source: AgentInstanceId
): void {
  useDraftSourcesStore.setState((state) =>
    state.picks[contextKey] === source
      ? state
      : { picks: { ...state.picks, [contextKey]: source } }
  )
}

/** The draft is gone: closed, or its conversation says what it runs on. */
export function dropDraftSource(contextKey: string): void {
  useDraftSourcesStore.setState((state) => {
    if (!(contextKey in state.picks)) return state
    const picks = { ...state.picks }
    delete picks[contextKey]
    return { picks }
  })
}

/** Test-only: no draft has a pick. */
export function resetDraftSourcesForTest(): void {
  useDraftSourcesStore.setState({ picks: {} })
}
