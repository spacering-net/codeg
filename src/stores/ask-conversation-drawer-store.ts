import { create } from "zustand"
import type { LinkedConversationKind } from "@/hooks/use-ask-conversations"
import type { AgentType, PromptDraft } from "@/lib/types"
import {
  clearConnectSelection,
  setConnectSelection,
} from "@/lib/selector-prefs-storage"
import { registerBackendScopedStoreReset } from "@/stores/backend-scoped-store-reset"
import { randomUUID } from "@/lib/utils"

/** A retained linked conversation in the auxiliary panel. */
export interface AskConversationDrawerTarget {
  /** ACP connection key of the panel's surface — stable for as long as this
   *  target is open, and the panel's remount key. */
  contextKey: string
  /** An ask conversation, or a check of a message (the personal agent's "is
   *  this right?"): which of its main conversation's lists it is on. A new
   *  one is always an ask. */
  kind: LinkedConversationKind
  /** The main conversation the ask belongs to (its list is where the panel's
   *  header looks the ask's title up). */
  parentConversationId: number
  /** The ask conversation, or `null` until a new ask's first send creates it. */
  conversationId: number | null
  agentType: AgentType
  /** Folder the conversation runs in — the ask's own, or (for a new one) the
   *  main conversation's when the ask was composed, which is where its row is
   *  created. */
  folderId: number
  /** Fallback cwd while the folder list doesn't know `folderId` yet. */
  workingDir: string | null
  /** A new ask's first message, sent as soon as the panel's agent is ready. */
  initialSend: { draft: PromptDraft; modeId: string | null } | null
}

export type AskTabTarget = AskConversationDrawerTarget

type ExistingArgs = Omit<AskTabTarget, "contextKey" | "initialSend"> & {
  /** Tab conversation holding the selection when opened from an ask-of-an-ask. */
  sourceParentId?: number
}
type NewArgs = Omit<ExistingArgs, "conversationId" | "kind"> & {
  initialSend?: AskTabTarget["initialSend"]
  configValues?: Record<string, string> | null
}

interface AskConversationDrawerState {
  target: AskTabTarget | null
  activeByParent: Record<number, AskTabTarget>
  targets: Record<string, AskTabTarget>
  parentId: number | null
  revealRequest: number
  collapseRequest: number
  discardArmed: boolean
  creatingKey: string | null
  creatingKeys: Record<string, boolean>
  openExisting: (args: ExistingArgs) => boolean
  openNew: (args: NewArgs) => boolean
  followParent: (parentId: number | null) => void
  removeConversation: (conversationId: number) => void
  pruneTarget: (key: string) => void
  setCreated: (key: string, id: number, parentId: number) => void
  consumeInitialSend: (key: string) => void
  setCreating: (key: string, creating: boolean) => void
  reset: () => void
  close: () => boolean
}

// Kept under the old export name so selection/check entry points keep one API.
// Visibility belongs to AuxPanel; replacing an unsent target is the only
// operation that needs a second deliberate attempt.
export const useAskConversationDrawerStore =
  create<AskConversationDrawerState>()((set, get) => {
    const publish = (
      target: AskTabTarget,
      slotParentId = target.parentConversationId
    ) =>
      set((s) => {
        const targets = { ...s.targets }
        const previous = s.activeByParent[slotParentId]
        if (
          previous &&
          previous.contextKey !== target.contextKey &&
          previous.initialSend &&
          s.discardArmed
        ) {
          // A second replacement deliberately discards the queued message.
          // Sends already admitted remain mounted until idle.
          delete targets[previous.contextKey]
          clearConnectSelection(previous.contextKey)
        }
        const activeByParent = {
          ...s.activeByParent,
          [slotParentId]: target,
        }
        if (
          slotParentId !== target.parentConversationId &&
          (!activeByParent[target.parentConversationId] ||
            (previous != null &&
              activeByParent[target.parentConversationId]?.contextKey ===
                previous.contextKey))
        ) {
          activeByParent[target.parentConversationId] = target
        }
        return {
          target,
          parentId: slotParentId,
          activeByParent,
          targets: { ...targets, [target.contextKey]: target },
          discardArmed: false,
          revealRequest: s.revealRequest + 1,
        }
      })
    const mayReplace = (slotParentId: number) => {
      const s = get()
      const old = s.activeByParent[slotParentId]
      if (!old || !old.initialSend || s.discardArmed) return true
      set({ discardArmed: true })
      return false
    }
    const update = (key: string, patch: Partial<AskTabTarget>) =>
      set((s) => {
        const old = s.targets[key]
        if (!old) return s
        const target = { ...old, ...patch }
        const activeByParent = { ...s.activeByParent }
        // Keep source-tab aliases when the backend normalizes an ask of an
        // ask to its root parent. Background callbacks update every alias.
        for (const [parent, remembered] of Object.entries(activeByParent)) {
          if (remembered.contextKey === key)
            activeByParent[Number(parent)] = target
        }
        if (!activeByParent[target.parentConversationId]) {
          activeByParent[target.parentConversationId] = target
        }
        return {
          targets: { ...s.targets, [key]: target },
          activeByParent,
          target: s.target?.contextKey === key ? target : s.target,
        }
      })
    return {
      target: null,
      activeByParent: {},
      targets: {},
      parentId: null,
      revealRequest: 0,
      collapseRequest: 0,
      discardArmed: false,
      creatingKey: null,
      creatingKeys: {},
      followParent: (parentId) =>
        set((s) => ({
          parentId,
          target:
            parentId == null ? null : (s.activeByParent[parentId] ?? null),
          discardArmed: false,
        })),
      openExisting: ({ sourceParentId, ...args }) => {
        const slotParentId = sourceParentId ?? args.parentConversationId
        const s = get()
        const existing = Object.values(s.targets).find(
          (t) => t.conversationId === args.conversationId
        )
        if (
          s.activeByParent[slotParentId]?.contextKey !== existing?.contextKey &&
          !mayReplace(slotParentId)
        )
          return false
        const nextTarget = existing
          ? !existing.workingDir && args.workingDir
            ? { ...existing, workingDir: args.workingDir }
            : existing
          : {
              ...args,
              contextKey: `ask-drawer-${args.conversationId}`,
              initialSend: null,
            }
        publish(nextTarget, slotParentId)
        return true
      },
      openNew: ({
        configValues,
        initialSend = null,
        sourceParentId,
        ...args
      }) => {
        const slotParentId = sourceParentId ?? args.parentConversationId
        if (!mayReplace(slotParentId)) return false
        const contextKey = `ask-drawer-new-${randomUUID()}`
        if (configValues)
          setConnectSelection(contextKey, args.agentType, configValues)
        publish(
          {
            ...args,
            initialSend,
            kind: "ask",
            contextKey,
            conversationId: null,
          },
          slotParentId
        )
        return true
      },
      setCreated: (key, conversationId, parentConversationId) =>
        update(key, { conversationId, parentConversationId }),
      consumeInitialSend: (key) => {
        update(key, { initialSend: null })
        set({ discardArmed: false })
      },
      setCreating: (key, creating) =>
        set((s) => {
          const creatingKeys = { ...s.creatingKeys }
          if (creating) creatingKeys[key] = true
          else delete creatingKeys[key]
          return {
            creatingKeys,
            creatingKey: creating
              ? key
              : s.creatingKey === key
                ? null
                : s.creatingKey,
          }
        }),
      removeConversation: (id) =>
        set((s) => {
          const targets = { ...s.targets }
          const activeByParent = { ...s.activeByParent }
          const creatingKeys = { ...s.creatingKeys }
          let creatingKey = s.creatingKey
          for (const target of Object.values(targets)) {
            if (target.conversationId !== id) continue
            clearConnectSelection(target.contextKey)
            delete targets[target.contextKey]
            delete creatingKeys[target.contextKey]
            if (creatingKey === target.contextKey) creatingKey = null
            for (const [parent, remembered] of Object.entries(activeByParent)) {
              if (remembered.contextKey === target.contextKey)
                delete activeByParent[Number(parent)]
            }
          }
          return {
            targets,
            activeByParent,
            creatingKeys,
            creatingKey,
            target: s.target?.conversationId === id ? null : s.target,
          }
        }),
      pruneTarget: (key) =>
        set((s) => {
          const existing = s.targets[key]
          if (!existing) return s
          const stillRemembered = Object.values(s.activeByParent).some(
            (item) => item.contextKey === key
          )
          if (
            stillRemembered ||
            s.creatingKeys[key] ||
            existing.initialSend != null
          ) {
            return s
          }
          clearConnectSelection(key)
          const targets = { ...s.targets }
          delete targets[key]
          const creatingKeys = { ...s.creatingKeys }
          delete creatingKeys[key]
          return {
            targets,
            creatingKeys,
            target: s.target?.contextKey === key ? null : s.target,
          }
        }),
      reset: () =>
        set((s) => {
          for (const key of Object.keys(s.targets)) {
            clearConnectSelection(key)
          }
          return {
            target: null,
            activeByParent: {},
            targets: {},
            parentId: null,
            revealRequest: 0,
            collapseRequest: 0,
            discardArmed: false,
            creatingKey: null,
            creatingKeys: {},
          }
        }),
      close: () => {
        set((s) => ({ collapseRequest: s.collapseRequest + 1 }))
        return true
      },
    }
  })

registerBackendScopedStoreReset(() =>
  useAskConversationDrawerStore.getState().reset()
)
