"use client"

/**
 * A conversation whose account was removed and that no other account can take
 * over with its history: it stays as it is, and the way on is a new one that
 * starts with a mention of it.
 */

import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"

import {
  useAgentInstances,
  type InstanceChoice,
} from "@/components/agents/instance-picker"
import { addReferenceToDraft } from "@/components/chat/composer/add-to-draft"
import { accountHoldOf } from "@/components/chat/composer/composer-account"
import { NoticeLine } from "@/components/chat/composer/composer-notice"
import { sessionToSuggestion } from "@/components/chat/composer/suggestion/adapters"
import {
  movedByHand,
  newStartAccounts,
  openAccounts,
  useMovePlans,
} from "@/components/chat/move-accounts"
import { Button } from "@/components/ui/button"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { subscribeAgentReadiness } from "@/lib/api/agent-readiness"
import { buildNewConversationDraftStorageKey } from "@/lib/message-input-draft"
import {
  emitAttachSessionToSession,
  type MentionedConversation,
} from "@/lib/session-attachment-events"
import type { DbConversationSummary } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { setDraftAccount } from "@/stores/draft-accounts-store"
import { useTabStore } from "@/stores/tab-store"

/** What a new conversation takes from the one it goes on from. */
export type ContinuedConversation = MentionedConversation &
  Pick<DbConversationSummary, "folder_id">

/**
 * "Continue in a new conversation": opens a draft in the conversation's
 * folder, on one of `accounts` (the folder's own when it is among them), with
 * a mention of the conversation in its input. Sending it is the person's.
 */
export function ContinueInNewButton({
  conversation,
  accounts,
  size,
  onOpened,
}: {
  conversation: ContinuedConversation
  accounts: readonly InstanceChoice[]
  size?: "xs"
  onOpened?: () => void
}) {
  const t = useTranslations("Folder.chat.composerNotices")
  const route = useOptionalWorkbenchRoute()
  const folder = useAppWorkspaceStore((s) =>
    s.allFolders.find((f) => f.id === conversation.folder_id)
  )
  const account =
    accounts.find((choice) => choice.id === folder?.default_agent_instance) ??
    accounts[0]
  if (!folder || !account) return null

  const open = () => {
    route?.openConversations()
    const tabs = useTabStore.getState()
    const { tabId, agentType } = tabs.openNewConversationTab(
      folder.id,
      folder.path,
      { forceAgent: conversation.agent_type }
    )
    // Kept when the draft is opened again without naming an agent, as the
    // phone does on its way there. One still switching to it is left to that.
    const draft = useTabStore.getState().rawTabs.find((tab) => tab.id === tabId)
    if (draft?.agentType === agentType) tabs.confirmDraftAgent(tabId, agentType)
    setDraftAccount(tabId, account.id)
    // A composer on screen takes the mention; one still to open reads it
    // from its saved draft.
    if (!emitAttachSessionToSession({ tabId, conversation })) {
      addReferenceToDraft(
        buildNewConversationDraftStorageKey(tabId),
        sessionToSuggestion(conversation).reference
      )
    }
    onOpened?.()
  }

  return (
    <Button type="button" size={size} onClick={open}>
      {t("continueInNew")}
    </Button>
  )
}

/** Over the composer of a conversation that can't go on (see above); nothing
 *  over any other. */
export function StrandedConversationNotice({
  conversationId,
  loadedRow,
  account,
}: {
  conversationId: number
  /** The row as the open conversation loaded it, for one the workspace list
   *  doesn't carry. */
  loadedRow: DbConversationSummary | null | undefined
  /** The account it is recorded on. */
  account: AgentInstanceId
}) {
  const t = useTranslations("Folder.chat.composerNotices")
  const listed = useAppWorkspaceStore((s) =>
    s.conversations.find((c) => c.id === conversationId)
  )
  const conversation = listed ?? loadedRow
  const agentType = conversation?.agent_type
  const { instances } = useAgentInstances()
  const gone =
    conversation != null &&
    movedByHand(conversation.kind) &&
    accountHoldOf(conversation.agent_type, account, instances) === "removed"
  const accounts = useMemo(
    () =>
      gone && agentType ? openAccounts(agentType, instances, account) : [],
    [gone, agentType, instances, account]
  )
  const ids = useMemo(() => accounts.map((choice) => choice.id), [accounts])
  const [revision, setRevision] = useState(0)
  const { plans } = useMovePlans(gone ? conversationId : null, ids, revision)

  // Whether an account can be used isn't known yet as the app starts, and
  // changes with a sign-in: those are asked about again as it does.
  const waiting = ids.filter((id) => {
    const read = plans.get(id)
    return (
      read?.state !== "ready" ||
      (read.plan.type === "refuse" &&
        read.plan.reason.type === "target_not_ready")
    )
  })
  const waitingRef = useRef(waiting)
  useEffect(() => {
    waitingRef.current = waiting
  })
  const readAgain = useCallback(() => setRevision((n) => n + 1), [])
  useEffect(() => {
    if (!gone) return
    return subscribeAgentReadiness((snapshot) => {
      if (waitingRef.current.includes(snapshot.instance)) readAgain()
    }, readAgain)
  }, [gone, readAgain])

  const starts = newStartAccounts(accounts, plans)
  if (!conversation || starts.length === 0) return null
  return (
    <NoticeLine slot="stranded-conversation" text={t("accountStranded")}>
      <ContinueInNewButton
        conversation={conversation}
        accounts={starts}
        size="xs"
      />
    </NoticeLine>
  )
}
