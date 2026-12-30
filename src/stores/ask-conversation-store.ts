import { create } from "zustand"
import type { LinkedConversationKind } from "@/hooks/use-ask-conversations"
import type { AgentInstanceId } from "@/lib/agent-contract"
import type { AgentType, PromptDraft } from "@/lib/types"
import {
  clearConnectSelection,
  setConnectSelection,
} from "@/lib/selector-prefs-storage"
import { randomUUID } from "@/lib/utils"
import { registerBackendScopedStoreReset } from "@/stores/backend-scoped-store-reset"
import { dropDraftSource, setDraftSource } from "@/stores/draft-sources-store"

function releaseSelection(key: string) {
  clearConnectSelection(key)
  dropDraftSource(key)
}

interface AskSource {
  parentConversationId: number
  agentType: AgentType
  folderId: number
  workingDir: string | null
}

interface NewAsk extends AskSource {
  agentInstance?: AgentInstanceId | null
  initialSend: { draft: PromptDraft; modeId: string | null }
  configValues?: Record<string, string> | null
}

interface ExistingAsk extends AskSource {
  kind: LinkedConversationKind
  conversationId: number
}

export interface AskTarget extends AskSource {
  // Stable across first send. The transcript, ACP connection and editor
  // draft all live under this key, even after the server assigns a row.
  contextKey: string
  kind: LinkedConversationKind
  conversationId: number | null
  /** Set when the first send turns a draft into a persisted conversation.
   * The running editor still owns its original, negative session id. */
  runtimeConversationId?: number
  initialSend: NewAsk["initialSend"] | null
  /** A send is on its way (`CanvasConversationSurface.onCreatingChange`). */
  creating: boolean
}

interface AskState {
  targets: Record<string, AskTarget>
  /** One selection per source tab. An ask of an ask can also be reached
   * from the root conversation the server filed it under. */
  selected: Record<number, string>
  /** A new object even for a repeat click on the same row. A background
   * status change or a first-send acknowledgement must never reopen a panel. */
  reveal: { parentId: number } | null
  discardArmed: string | null
  openExisting: (args: ExistingAsk, sourceId?: number) => boolean
  openNew: (args: NewAsk) => boolean
  /** Bring back the ask selected for this source, as it is. */
  showSelected: (parentId: number) => void
  setCreated: (
    key: string,
    conversationId: number,
    parentId: number,
    runtimeConversationId: number
  ) => void
  consumeInitialSend: (key: string) => void
  setCreating: (key: string, creating: boolean) => void
  removeConversation: (id: number) => void
  retainSources: (openIds: ReadonlySet<number | null>) => void
  prune: (key: string) => void
  reset: () => void
}

export function selectedAsk(state: AskState, parentId: number | null) {
  return parentId == null
    ? null
    : (state.targets[state.selected[parentId]] ?? null)
}

// Keep the key used by the previous UI so existing drafts survive the move.
export function savedAskKey(id: number) {
  return `ask-drawer-${id}`
}

/** A tab joining a docked conversation should see the same live turns,
 * including the ones the agent hasn't written to its history yet. */
export function mountedAskRuntimeId(id: number | null) {
  if (id == null) return null
  const ask = Object.values(useAskConversationStore.getState().targets).find(
    (target) => target.conversationId === id
  )
  return ask?.runtimeConversationId ?? ask?.conversationId ?? null
}

export const useAskConversationStore = create<AskState>()((set, get) => {
  const select = (
    parentId: number,
    next: AskTarget,
    config?: NewAsk["configValues"],
    agentInstance?: NewAsk["agentInstance"]
  ) => {
    const state = get()
    const old = selectedAsk(state, parentId)
    const replacing = old && old.contextKey !== next.contextKey
    // Collapsing and switching parent tabs are safe. Only a replacement
    // can discard the selection bubble's one copy of a queued question.
    if (replacing && old.initialSend && state.discardArmed !== old.contextKey) {
      set({ discardArmed: old.contextKey })
      return false
    }
    const targets = { ...state.targets, [next.contextKey]: next }
    if (replacing && old.initialSend) {
      releaseSelection(old.contextKey)
      delete targets[old.contextKey]
    }
    if (agentInstance) setDraftSource(next.contextKey, agentInstance)
    if (config) setConnectSelection(next.contextKey, next.agentType, config)
    set({
      targets,
      selected: { ...state.selected, [parentId]: next.contextKey },
      reveal: { parentId },
      discardArmed: null,
    })
    return true
  }

  const update = (key: string, patch: Partial<AskTarget>) => {
    const { targets, selected } = get()
    const current = targets[key]
    if (!current) return
    const target = { ...current, ...patch }
    const parent = patch.parentConversationId
    set({
      targets: { ...targets, [key]: target },
      // Keep the original tab's selection when the server resolves a
      // different parent. Don't displace another question opened since.
      selected:
        parent != null &&
        !selected[parent] &&
        Object.values(selected).includes(key)
          ? { ...selected, [parent]: key }
          : selected,
    })
  }

  return {
    targets: {},
    selected: {},
    reveal: null,
    discardArmed: null,
    openExisting: (args, sourceId = args.parentConversationId) => {
      const existing = Object.values(get().targets).find(
        (row) => row.conversationId === args.conversationId
      )
      return select(
        sourceId,
        existing ?? {
          ...args,
          // Reuse existing editor drafts and live connections.
          contextKey: savedAskKey(args.conversationId),
          initialSend: null,
          creating: false,
        }
      )
    },
    openNew: ({ configValues, agentInstance, ...args }) =>
      select(
        args.parentConversationId,
        {
          ...args,
          contextKey: `ask-drawer-new-${randomUUID()}`,
          kind: "ask",
          conversationId: null,
          creating: false,
        },
        configValues,
        agentInstance
      ),
    showSelected: (parentId) => {
      if (selectedAsk(get(), parentId)) set({ reveal: { parentId } })
    },
    setCreated: (
      key,
      conversationId,
      parentConversationId,
      runtimeConversationId
    ) =>
      update(key, {
        conversationId,
        parentConversationId,
        runtimeConversationId,
      }),
    consumeInitialSend: (key) => update(key, { initialSend: null }),
    setCreating: (key, creating) => update(key, { creating }),
    removeConversation: (id) => {
      const state = get()
      const targets = { ...state.targets }
      const selected = { ...state.selected }
      delete selected[id]
      for (const target of Object.values(targets)) {
        if (target.conversationId !== id && target.parentConversationId !== id)
          continue
        releaseSelection(target.contextKey)
        delete targets[target.contextKey]
      }
      for (const [parent, key] of Object.entries(selected)) {
        if (!targets[key]) delete selected[Number(parent)]
      }
      set({ targets, selected })
    },
    // Closing a source tab releases its editor. Switching tabs, or hiding
    // one behind a route, leaves the whole selection intact. So does closing
    // it on a question with no conversation yet: its text is only here.
    retainSources: (openIds) => {
      const state = get()
      const closed = Object.keys(state.selected)
        .map(Number)
        .filter(
          (id) =>
            !openIds.has(id) && selectedAsk(state, id)?.conversationId !== null
        )
      if (closed.length === 0) return
      const selected = { ...state.selected }
      for (const id of closed) delete selected[id]
      set({ selected, discardArmed: null })
    },
    // Replaced surfaces stay live through creation and streaming. Their
    // owner calls this when the connection has settled.
    prune: (key) => {
      const state = get()
      const row = state.targets[key]
      if (
        !row ||
        row.creating ||
        row.initialSend ||
        Object.values(state.selected).includes(key)
      )
        return
      releaseSelection(key)
      const targets = { ...state.targets }
      delete targets[key]
      set({ targets })
    },
    reset: () => {
      for (const key of Object.keys(get().targets)) releaseSelection(key)
      set({ targets: {}, selected: {}, reveal: null, discardArmed: null })
    },
  }
})

registerBackendScopedStoreReset(() =>
  useAskConversationStore.getState().reset()
)
