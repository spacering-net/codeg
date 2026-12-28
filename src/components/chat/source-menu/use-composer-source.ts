"use client"

import { useEffect, useMemo, useState } from "react"

import {
  conversationSourceOf,
  sourceOfKind,
} from "@/components/agents/source-picker"
import type {
  AgentInstanceId,
  KindSources,
  NextPick,
  OutReason,
  PickOutcome,
  PickReason,
} from "@/lib/agent-contract"
import { previewSource } from "@/lib/api/sources"
import type { AgentType, DbConversationSummary } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  selectSessionView,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import { useConversationSource } from "@/stores/conversation-source-store"
import {
  dropDraftSource,
  setDraftSource,
  useDraftSourcesStore,
} from "@/stores/draft-sources-store"
import {
  refusalAsOutcome,
  useSourceRefused,
  type SourceRefusal,
} from "@/stores/source-refusals-store"
import { useSources } from "@/stores/sources-store"

import { folderLimits, needsUser, sourceHoldOf } from "./source-state"

/** What the menu beside the composer's agent settings shows and changes. */
export interface ComposerSourceMenu {
  /** The saved conversation; `null` for a draft. */
  conversationId: number | null
  /** The one in use; `null` while a draft waits for the user to pick. */
  value: AgentInstanceId | null
  /** Picked for the next message. */
  next: NextPick | null
  /** Why that one can't be used: it stays picked until the user picks
   *  another or takes it back. */
  nextGone: OutReason | null
  /** Why it is that one. */
  reason: PickReason | null
  /** Why it can't be used any more. */
  gone: OutReason | null
  /** The conversation isn't switched automatically. */
  stays: boolean
  /** The ones the folder may use; `null`: any. A draft's only, as the
   *  backend says it for a conversation. */
  limits: AgentInstanceId[] | null
  /** No change now: the first message is on its way, or it is a sub-agent's,
   *  whose parent chose. */
  locked: boolean
  /** Sets a draft's. */
  onDraftPick: (source: AgentInstanceId) => void
}

export interface UseComposerSourceOptions {
  /** The surface's connection key, which a draft's pick is kept under. */
  contextKey: string
  agentType: AgentType
  /** Its folder, for what that is limited to; `null` for a chat without
   *  one. */
  folderId: number | null
  /** The conversation's row; `null` for a draft. */
  conversationId: number | null
  /** The row as the open conversation loaded it, for one the workspace list
   *  doesn't carry (an ask). */
  loadedRow:
    | Pick<DbConversationSummary, "agent_instance" | "kind">
    | null
    | undefined
  /** The runtime session shown, which says what it runs on. */
  runtimeConversationId: number
  /** No change now: the first message is on its way. */
  locked: boolean
  /** Asked as the surface unmounts: whether its draft is still open, so its
   *  pick is kept for the next mount. Memoized. Absent: the draft's owner
   *  drops the pick with it. */
  isDraftOpen?: () => boolean
}

export interface ComposerSource {
  /** What the conversation runs on, or its draft would; `null` while nothing
   *  says it. */
  source: AgentInstanceId | null
  /** What connects and creators are told: a draft's pick by hand. Without one
   *  the backend picks by the rules. */
  agentInstance: AgentInstanceId | undefined
  /** What a draft without a pick starts on, or a conversation whose first
   *  message was refused, or why on none. */
  preview: PickOutcome | null
  /** Why nothing can be sent on what the next message goes to: a draft's
   *  pick, the one picked in a conversation, else the one it runs on. */
  hold: OutReason | null
  /** What the last message was refused for: nothing could be picked for it. */
  refused: SourceRefusal | null
  /** Nothing starts or is sent until the user does something: `hold`, or
   *  nothing is picked (`preview`). */
  held: boolean
  /** What its folder is limited to; `null`: any. */
  limits: readonly AgentInstanceId[] | null
  menu: ComposerSourceMenu
}

const BY_HAND: PickReason = { type: "by_hand" }

/** What a new conversation of the kind starts on in `folderId`, asked for
 *  only where the folder makes it differ from the kind's own. */
function usePreview(
  current: KindSources | null,
  folderId: number | null,
  limits: readonly AgentInstanceId[] | null
): PickOutcome | null {
  const [read, setRead] = useState<{
    of: KindSources
    folderId: number
    outcome: PickOutcome
  } | null>(null)
  const limited = limits !== null
  useEffect(() => {
    if (!current || folderId === null || !limited) return
    let live = true
    previewSource(current.kind, folderId).then(
      (outcome) => {
        if (live) setRead({ of: current, folderId, outcome })
      },
      (error: unknown) => console.warn("[ComposerSource] preview:", error)
    )
    return () => {
      live = false
    }
  }, [current, folderId, limited])
  if (!current) return null
  if (!limited) return current.next
  // The last answer stands while the list is read again.
  return read?.folderId === folderId && read.of.kind === current.kind
    ? read.outcome
    : null
}

/** What a surface's conversation, or its draft, runs on. */
export function useComposerSource({
  contextKey,
  agentType,
  folderId,
  conversationId,
  loadedRow,
  runtimeConversationId,
  locked,
  isDraftOpen,
}: UseComposerSourceOptions): ComposerSource {
  const persisted = conversationId !== null
  const { current } = useSources(agentType)
  const pick =
    sourceOfKind(
      agentType,
      useDraftSourcesStore((s) => s.picks[contextKey])
    ) ?? undefined
  const read = useConversationSource(conversationId)
  // `null`: the agent's own settings; `undefined`: the row isn't listed.
  const listed = useAppWorkspaceStore((s) => {
    const row = s.conversations.find((c) => c.id === conversationId)
    return row ? (row.agent_instance ?? null) : undefined
  })
  const row =
    listed === undefined && loadedRow
      ? (loadedRow.agent_instance ?? null)
      : listed
  const isChild = useAppWorkspaceStore((s) => {
    const of = s.conversations.find((c) => c.id === conversationId) ?? loadedRow
    return persisted && of?.kind === "delegate"
  })
  // Said by the session itself, a draft's included.
  const said = sourceOfKind(
    agentType,
    useConversationRuntimeStore(
      (s) => selectSessionView(s, runtimeConversationId)?.instance
    )
  )
  const picked = useConversationRuntimeStore(
    (s) => selectSessionView(s, runtimeConversationId)?.picked
  )
  const allowed = useAppWorkspaceStore((s) =>
    folderLimits(s.allFolders, folderId, agentType)
  )
  const limits = persisted ? null : allowed
  const refused = useSourceRefused(conversationId)
  // Refused as it began, it is still picked for by the rules, as a draft is:
  // so what settles it may be done anywhere.
  const undecided = !persisted || refused !== null
  const rules = usePreview(undecided ? current : null, folderId, allowed)
  const preview = rules ?? refusalAsOutcome(refused)

  // The row says it from here on.
  const rowRead = persisted && row !== undefined
  useEffect(() => {
    if (rowRead) dropDraftSource(contextKey)
  }, [contextKey, rowRead])
  useEffect(() => {
    if (!isDraftOpen) return
    return () => {
      if (!isDraftOpen()) dropDraftSource(contextKey)
    }
  }, [contextKey, isDraftOpen])

  const recorded =
    row === undefined ? null : conversationSourceOf(agentType, row)
  // Picked again as the first message goes out: what was opened meanwhile, for
  // its models, only says it once that is on its way.
  const planned =
    preview?.type === "picked" && !(locked && said !== null) ? preview : null
  const source = persisted
    ? // A row just created isn't listed yet: it has the draft's pick.
      (read?.instance ?? said ?? recorded ?? pick ?? null)
    : (pick ?? planned?.instance ?? said ?? null)
  const next = read?.next ?? null
  const nextGone = next ? sourceHoldOf(current, next.instance, allowed) : null
  const hold = persisted
    ? next
      ? nextGone
      : (read?.gone ?? null)
    : pick !== undefined && !locked
      ? sourceHoldOf(current, pick, limits)
      : null
  const held =
    hold !== null ||
    (needsUser(preview) && (persisted || (!locked && pick === undefined)))
  const reason: PickReason | null = persisted
    ? (read?.reason ?? null)
    : pick !== undefined
      ? BY_HAND
      : (planned?.reason ?? picked ?? null)
  const gone = persisted ? (read?.gone ?? null) : hold
  const stays = read?.stays === true

  const menu = useMemo<ComposerSourceMenu>(
    () => ({
      conversationId,
      value: source,
      next,
      nextGone,
      reason,
      gone,
      stays,
      limits,
      locked: persisted ? isChild : locked,
      onDraftPick: (id) => setDraftSource(contextKey, id),
    }),
    [
      contextKey,
      conversationId,
      gone,
      isChild,
      limits,
      locked,
      next,
      nextGone,
      persisted,
      reason,
      source,
      stays,
    ]
  )
  return {
    source,
    agentInstance: persisted ? undefined : pick,
    preview,
    hold,
    refused,
    held,
    limits: allowed,
    menu,
  }
}
