import { create } from "zustand"
import type { LinkedConversationKind } from "@/hooks/use-ask-conversations"
import type { AgentType, PromptDraft } from "@/lib/types"
import {
  clearConnectSelection,
  setConnectSelection,
} from "@/lib/selector-prefs-storage"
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

type ExistingArgs = Omit<AskTabTarget, "contextKey" | "initialSend">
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
  setCreated: (key: string, id: number, parentId: number) => void
  consumeInitialSend: (key: string) => void
  setCreating: (key: string, creating: boolean) => void
  close: () => boolean
}

// Kept under the old export name so selection/check entry points keep one API.
// Visibility belongs to AuxPanel; replacing an unsent target is the only
// operation that needs a second deliberate attempt.
export const useAskConversationDrawerStore =
  create<AskConversationDrawerState>()((set, get) => {
    const publish = (target: AskTabTarget) =>
      set((s) => {
        const targets = { ...s.targets }
        const previous = s.activeByParent[target.parentConversationId]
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
        return {
          target,
          parentId: target.parentConversationId,
          activeByParent: {
            ...s.activeByParent,
            [target.parentConversationId]: target,
          },
          targets: { ...targets, [target.contextKey]: target },
          discardArmed: false,
          revealRequest: s.revealRequest + 1,
        }
      })
    const mayReplace = (parentId: number) => {
      const s = get()
      const old = s.activeByParent[parentId]
      if (
        !old ||
        (!old.initialSend && !s.creatingKeys[old.contextKey]) ||
        s.discardArmed
      )
        return true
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
      openExisting: (args) => {
        const s = get()
        const existing = Object.values(s.targets).find(
          (t) => t.conversationId === args.conversationId
        )
        if (
          s.activeByParent[args.parentConversationId]?.contextKey !==
            existing?.contextKey &&
          !mayReplace(args.parentConversationId)
        )
          return false
        publish(
          existing ?? {
            ...args,
            contextKey: `ask-drawer-${args.conversationId}`,
            initialSend: null,
          }
        )
        return true
      },
      openNew: ({ configValues, initialSend = null, ...args }) => {
        if (!mayReplace(args.parentConversationId)) return false
        const contextKey = `ask-drawer-new-${randomUUID()}`
        if (configValues)
          setConnectSelection(contextKey, args.agentType, configValues)
        publish({
          ...args,
          initialSend,
          kind: "ask",
          contextKey,
          conversationId: null,
        })
        return true
      },
      setCreated: (key, conversationId, parentConversationId) =>
        update(key, { conversationId, parentConversationId }),
      consumeInitialSend: (key) => {
        update(key, { initialSend: null })
        set({ discardArmed: false })
      },
      setCreating: (key, creating) =>
        set((s) => ({
          creatingKeys: { ...s.creatingKeys, [key]: creating },
          creatingKey: creating
            ? key
            : s.creatingKey === key
              ? null
              : s.creatingKey,
        })),
      removeConversation: (id) =>
        set((s) => {
          const targets = { ...s.targets }
          const activeByParent = { ...s.activeByParent }
          for (const target of Object.values(targets)) {
            if (target.conversationId !== id) continue
            clearConnectSelection(target.contextKey)
            delete targets[target.contextKey]
            for (const [parent, remembered] of Object.entries(activeByParent)) {
              if (remembered.contextKey === target.contextKey)
                delete activeByParent[Number(parent)]
            }
          }
          return {
            targets,
            activeByParent,
            target: s.target?.conversationId === id ? null : s.target,
          }
        }),
      close: () => {
        set((s) => ({ collapseRequest: s.collapseRequest + 1 }))
        return true
      },
    }
  })
