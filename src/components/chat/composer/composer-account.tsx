"use client"

import { useEffect, useMemo, type CSSProperties } from "react"
import { useTranslations } from "next-intl"

import {
  AgentInstanceLabel,
  instanceOf,
  liveInstancesOfKind,
  useAgentInstanceChoices,
  useAgentInstances,
} from "@/components/agents/instance-picker"
import { COMPOSER_HOVER_PILL } from "@/components/chat/composer/composer-frame"
import { NoticeLine } from "@/components/chat/composer/composer-notice"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import type { AgentInstanceId, InstanceSummary } from "@/lib/agent-contract"
import type { AgentType, DbConversationSummary } from "@/lib/types"
import { cn } from "@/lib/utils"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  selectSessionView,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import {
  dropDraftAccount,
  setDraftAccount,
  useDraftAccountsStore,
} from "@/stores/draft-accounts-store"

/** The account a composer's agent runs on, and changing it. */
export interface ComposerAccountPicker {
  value: AgentInstanceId
  /** The conversation keeps its account: the chip only shows which one. */
  locked: boolean
  onChange: (account: AgentInstanceId) => void
}

/**
 * The account a draft of `kind` starts on: the one picked for it, else its
 * folder's default, else the kind's default account. One of another agent is
 * passed over. One removed or turned off since is not: it stays the draft's,
 * which waits for another pick (`accountHoldOf`) rather than going to a login
 * nobody chose.
 */
export function draftAccountOf(
  kind: AgentType,
  pick: AgentInstanceId | null | undefined,
  folderDefault: AgentInstanceId | null | undefined
): AgentInstanceId {
  for (const account of [pick, folderDefault]) {
    if (account && instanceOf(kind, account) === account) return account
  }
  return kind
}

/** Why nothing can be sent on an account: turned off, or removed. */
export type AccountHold = "off" | "removed"

/** What holds a draft on `account`, or `null`. The default account is always
 *  there; the others are taken at their word until they are read. */
export function accountHoldOf(
  kind: AgentType,
  account: AgentInstanceId,
  instances: readonly InstanceSummary[] | null
): AccountHold | null {
  if (account === kind || instances === null) return null
  const live = liveInstancesOfKind(instances, kind).find(
    (instance) => instance.id === account
  )
  if (!live) return "removed"
  return live.enabled === true ? null : "off"
}

export interface UseComposerAccountOptions {
  /** The surface's connection key, which a draft's pick is kept under. */
  contextKey: string
  agentType: AgentType
  /** The conversation's row, whose account rules; `null` for a draft. */
  conversationId: number | null
  /** The row as the open conversation loaded it, for one the workspace list
   *  doesn't carry (an ask). */
  loadedRow: Pick<DbConversationSummary, "agent_instance"> | null | undefined
  /** The runtime session shown, whose state is newer than the row. */
  runtimeConversationId: number
  /** The folder a draft will be created in. */
  folderId: number | null
  /** No change now: the first message is on its way. */
  locked: boolean
  /** Asked as the surface unmounts: whether its draft is still open, so its
   *  pick is kept for the next mount. Memoized. Absent: the draft's owner
   *  drops the pick with it. */
  isDraftOpen?: () => boolean
}

export interface ComposerAccount {
  account: AgentInstanceId
  /** `account` is the conversation's own: `false` while neither its row nor
   *  its session has been read, when it only stands in as the default. */
  known: boolean
  /** `account` as connects and creators take it: absent for the agent's
   *  default account. */
  agentInstance: AgentInstanceId | undefined
  /** Why a draft can't start on `account`: it doesn't connect or send until
   *  another one is picked, or this one is back. */
  hold: AccountHold | null
  /** Absent while `account` isn't known: the chip shows nothing then, not the
   *  default account. */
  picker: ComposerAccountPicker | undefined
}

/** The account of a surface's conversation, or of its draft. */
export function useComposerAccount({
  contextKey,
  agentType,
  conversationId,
  loadedRow,
  runtimeConversationId,
  folderId,
  locked,
  isDraftOpen,
}: UseComposerAccountOptions): ComposerAccount {
  const persisted = conversationId !== null
  const { instances } = useAgentInstances()
  const pick = useDraftAccountsStore((s) => s.picks[contextKey])
  const folderDefault = useAppWorkspaceStore((s) =>
    persisted || folderId == null
      ? null
      : (s.allFolders.find((f) => f.id === folderId)?.default_agent_instance ??
        null)
  )
  // `null`: the agent's default account; `undefined`: the row isn't listed.
  const listedAccount = useAppWorkspaceStore((s) => {
    const row = s.conversations.find((c) => c.id === conversationId)
    return row ? (row.agent_instance ?? null) : undefined
  })
  const rowAccount =
    listedAccount === undefined && loadedRow
      ? (loadedRow.agent_instance ?? null)
      : listedAccount
  // Said by the live session, so newer than the row after a move.
  const sessionAccount = useConversationRuntimeStore((s) =>
    persisted
      ? (selectSessionView(s, runtimeConversationId)?.instance ?? null)
      : null
  )
  const account = persisted
    ? instanceOf(
        agentType,
        // A row just created isn't listed yet: it has the draft's account.
        sessionAccount ?? (rowAccount === undefined ? pick : rowAccount)
      )
    : draftAccountOf(agentType, pick, folderDefault)
  const known =
    !persisted ||
    sessionAccount !== null ||
    rowAccount !== undefined ||
    pick !== undefined
  // The row says it from here on.
  const rowRead = persisted && rowAccount !== undefined
  useEffect(() => {
    if (rowRead) dropDraftAccount(contextKey)
  }, [contextKey, rowRead])
  useEffect(() => {
    if (!isDraftOpen) return
    return () => {
      if (!isDraftOpen()) dropDraftAccount(contextKey)
    }
  }, [contextKey, isDraftOpen])
  const isLocked = persisted || locked
  // Once its first message is on its way, the backend answers for it.
  const hold = isLocked ? null : accountHoldOf(agentType, account, instances)
  const picker = useMemo<ComposerAccountPicker>(
    () => ({
      value: account,
      locked: isLocked,
      onChange: (next) => setDraftAccount(contextKey, next),
    }),
    [account, contextKey, isLocked]
  )
  return {
    account,
    known,
    agentInstance: account === agentType ? undefined : account,
    hold,
    picker: known ? picker : undefined,
  }
}

/** Whether a draft's connection still runs on another account than `account`:
 *  the one it is switching away from. */
export function connectionOnOtherAccount(
  conn: {
    connectionId: string | null
    agentType: AgentType | null
    agentInstance?: AgentInstanceId | null
  },
  account: AgentInstanceId
): boolean {
  if (conn.connectionId == null || conn.agentType == null) return false
  return (conn.agentInstance ?? conn.agentType) !== account
}

/** Over a composer whose account can't be sent on: what became of it, and that
 *  another one is to be picked. */
export function ComposerAccountHoldLine({ hold }: { hold: AccountHold }) {
  const t = useTranslations("Folder.chat.composerNotices")
  return (
    <NoticeLine
      slot="composer-account-hold"
      text={hold === "off" ? t("accountOff") : t("accountRemoved")}
    />
  )
}

/**
 * The account chip beside the composer's agent settings: which account of the
 * agent this conversation runs on, changeable while it is a draft. Renders
 * nothing while the agent has a single account. A control of its own, never
 * inside the settings popover: nested layers lose their selection on WebKit.
 */
export function ComposerAccountChip({
  agentType,
  account,
  iconOnly = false,
  className,
  style,
}: {
  agentType: AgentType | null
  account: ComposerAccountPicker
  /** The account's colour only: the box is short of room. */
  iconOnly?: boolean
  className?: string
  style?: CSSProperties
}) {
  const t = useTranslations("AgentInstancePicker")
  const ta = useTranslations("AgentAccounts")
  const choices = useAgentInstanceChoices(agentType, account.value)
  if (agentType === null || !choices.shown) return null
  const held = choices.options.find((choice) => choice.id === choices.selected)
  if (!held) return null
  const name = held.removed ? t("removed") : held.name
  const state = held.off ? `, ${ta("badge.off")}` : ""
  const label = `${t("label")}: ${name}${state}`
  const face = (
    <>
      <AgentInstanceLabel
        choice={held}
        className={cn("gap-1.5", iconOnly && "[&>span:last-child]:sr-only")}
      />
      {held.off && !iconOnly ? (
        <span className="ms-1.5 shrink-0 text-muted-foreground">
          {ta("badge.off")}
        </span>
      ) : null}
    </>
  )
  return (
    <div className={cn("flex min-w-0", className)} style={style}>
      {account.locked ? (
        <span
          data-slot="composer-account"
          role="img"
          aria-label={label}
          title={label}
          className="flex h-8 max-w-32 min-w-0 items-center px-2 text-xs text-muted-foreground"
        >
          {face}
        </span>
      ) : (
        <Select
          value={choices.selected}
          onValueChange={(next) => {
            if (next !== choices.selected) account.onChange(next)
          }}
        >
          <SelectTrigger
            size="sm"
            data-slot="composer-account"
            aria-label={label}
            title={label}
            className={cn(
              COMPOSER_HOVER_PILL,
              "max-w-36 min-w-0 gap-1 px-2 text-xs dark:bg-transparent"
            )}
          >
            <SelectValue>{face}</SelectValue>
          </SelectTrigger>
          <SelectContent position="popper" align="end">
            {choices.options.map((choice) => (
              <SelectItem
                key={choice.id}
                value={choice.id}
                disabled={choice.removed || choice.off}
                textValue={choice.removed ? t("removed") : choice.name}
                badge={
                  choice.isDefault
                    ? ta("badge.default")
                    : choice.off
                      ? ta("badge.off")
                      : null
                }
              >
                <AgentInstanceLabel choice={choice} />
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      )}
    </div>
  )
}
