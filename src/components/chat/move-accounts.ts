"use client"

// What the limit card, the relay notices and the move dialog share: an
// account's name, the accounts a conversation can go to, what going there
// would do, and the words for a refusal.

import { useCallback, useEffect, useMemo, useState } from "react"
import { useTranslations } from "next-intl"

import {
  instanceChoices,
  useAgentInstances,
  type InstanceChoice,
} from "@/components/agents/instance-picker"
import {
  parseAgentInstanceId,
  parseMoveError,
  type AgentInstanceId,
  type HandoffReason,
  type Ineligible,
  type InstanceSummary,
  type MovePlan,
  type RefuseReason,
} from "@/lib/agent-contract"
import { getConversationMoveFacts } from "@/lib/api/conversation-move"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import type { AgentType, ConversationKind } from "@/lib/types"

/**
 * Whether a person moves conversations of this kind between accounts. A
 * delegated child belongs to its parent; loop runs and assistants take their
 * account from their own settings, and nobody is there to ask.
 */
export function movedByHand(kind: ConversationKind): boolean {
  return kind !== "delegate" && kind !== "loop" && kind !== "personal"
}

/**
 * An account as people call it: the default one by its agent, an added one by
 * its own name. One that is gone (or not read yet) keeps what its id says,
 * "Claude Code (work)", never the raw id.
 */
export function useAccountName(): (id: AgentInstanceId) => string {
  const t = useTranslations("ChatTranscript")
  const { instances } = useAgentInstances()
  return useCallback(
    (id) => {
      const parsed = parseAgentInstanceId(id)
      if (!parsed) return id
      const agent = getAgentLabel(parsed.kind)
      if (!parsed.slug) return agent
      const named = instances?.find((instance) => instance.id === id)?.name
      return named || t("instance", { agent, slug: parsed.slug })
    },
    [instances, t]
  )
}

/** The accounts of `kind` that are there and turned on, `current` included. */
export function openAccounts(
  kind: AgentType,
  instances: readonly InstanceSummary[] | null,
  current: AgentInstanceId
): InstanceChoice[] {
  return instanceChoices(kind, instances, current).options.filter(
    (choice) => !choice.off && !choice.removed
  )
}

/**
 * The accounts that could go on for `current`: the backup accounts first,
 * then the rest, each group in the accounts' own order.
 */
export function standInAccounts(
  kind: AgentType,
  instances: readonly InstanceSummary[] | null,
  current: AgentInstanceId
): InstanceChoice[] {
  const backups = new Set(
    (instances ?? [])
      .filter((instance) => instance.use_as_backup)
      .map((instance) => instance.id)
  )
  const others = openAccounts(kind, instances, current).filter(
    (choice) => choice.id !== current
  )
  return [
    ...others.filter((choice) => backups.has(choice.id)),
    ...others.filter((choice) => !backups.has(choice.id)),
  ]
}

/** What moving to one account would do, as far as it is known. */
export type MovePlanRead =
  | { state: "ready"; plan: MovePlan }
  | { state: "failed"; message: string }

type PlanReads = ReadonlyMap<AgentInstanceId, MovePlanRead>

const NO_READS: PlanReads = new Map()

/**
 * What moving `conversationId` to each of `accounts` would do, read now and
 * again on `reload` or when `revision` changes (something that decides
 * whether it can move at all did). An account not in the map is being read.
 */
export function useMovePlans(
  conversationId: number | null,
  accounts: readonly AgentInstanceId[],
  revision = 0
): { plans: PlanReads; reload: () => void } {
  const [round, setRound] = useState(0)
  const key =
    conversationId === null || accounts.length === 0
      ? null
      : JSON.stringify([conversationId, round, revision, ...accounts])
  const [read, setRead] = useState<{ key: string | null; plans: PlanReads }>({
    key: null,
    plans: NO_READS,
  })
  useEffect(() => {
    if (key === null) return
    const [id, , , ...targets] = JSON.parse(key) as [
      number,
      number,
      number,
      ...AgentInstanceId[],
    ]
    let live = true
    const settle = (target: AgentInstanceId, result: MovePlanRead) => {
      if (!live) return
      setRead((prev) => ({
        key,
        plans: new Map(prev.key === key ? prev.plans : NO_READS).set(
          target,
          result
        ),
      }))
    }
    for (const target of targets) {
      getConversationMoveFacts(id, target).then(
        ({ plan }) => settle(target, { state: "ready", plan }),
        (error: unknown) =>
          settle(target, { state: "failed", message: toErrorMessage(error) })
      )
    }
    return () => {
      live = false
    }
  }, [key])
  const reload = useCallback(() => setRound((n) => n + 1), [])
  return { plans: read.key === key ? read.plans : NO_READS, reload }
}

/** Why the conversation can't move as it is, whichever account is picked. */
export function ineligibleReason(
  read: MovePlanRead | undefined
): Ineligible | null {
  return read?.state === "ready" &&
    read.plan.type === "refuse" &&
    read.plan.reason.type === "ineligible"
    ? read.plan.reason.reason
    : null
}

/** The work a move would have to stop first; `null` when it is no matter of
 *  background work. */
export function backgroundWorkOf(
  read: MovePlanRead | undefined
): string[] | null {
  const reason = ineligibleReason(read)
  return reason?.type === "background_work" ? reason.tasks : null
}

/**
 * Whether the account can be asked to take the conversation. Background work
 * only has to be stopped first, and a check that failed is no refusal: the
 * move checks again itself.
 */
export function canTake(read: MovePlanRead | undefined): boolean {
  if (!read) return false
  if (read.state === "failed" || read.plan.type !== "refuse") return true
  return backgroundWorkOf(read) !== null
}

/**
 * The account offered while the person has chosen none: the first one not
 * refused. One still being checked keeps its place (and can't be used yet),
 * so an offer that can be clicked doesn't change as later answers come in.
 */
export function defaultTarget(
  accounts: readonly InstanceChoice[],
  plans: ReadonlyMap<AgentInstanceId, MovePlanRead>
): InstanceChoice | null {
  return (
    accounts.find((choice) => {
      const read = plans.get(choice.id)
      return !read || canTake(read)
    }) ?? null
  )
}

/** Whether a move there starts afresh with a summary, which the conversation's
 *  current session writes. */
export function needsSummary(read: MovePlanRead | undefined): boolean {
  return read?.state === "ready" && read.plan.type === "fresh_with_handoff"
}

/**
 * The accounts that could start a new conversation in place of one whose own
 * was removed: the usable ones, where none of `accounts` can take it with its
 * history. Empty where one can or might — an answer still out, a check that
 * failed, something about the conversation that passes — as that one moves.
 */
export function newStartAccounts(
  accounts: readonly InstanceChoice[],
  plans: ReadonlyMap<AgentInstanceId, MovePlanRead>
): InstanceChoice[] {
  const starts: InstanceChoice[] = []
  for (const choice of accounts) {
    const read = plans.get(choice.id)
    if (read?.state !== "ready") return []
    const refused = read.plan.type === "refuse" ? read.plan.reason.type : null
    if (refused === "target_not_ready") continue
    // A summary is no way on either: the session that would write it can't
    // be opened without its account.
    if (
      read.plan.type !== "fresh_with_handoff" &&
      refused !== "codeg_transcript" &&
      refused !== "other"
    ) {
      return []
    }
    starts.push(choice)
  }
  return starts
}

export interface MoveWords {
  /** Why it can't move. */
  refusal: (reason: RefuseReason) => string
  /** What a new session with a summary means, and why it is one. */
  handoff: (why: HandoffReason) => string
  /** What a rejected move says. */
  error: (error: unknown) => string
}

/** The words for a move's refusals and failures: never their codes. */
export function useMoveWords(): MoveWords {
  const t = useTranslations("ConversationMove")
  return useMemo(() => {
    const ineligible = (reason: Ineligible) =>
      reason.type === "background_work"
        ? t("ineligible.background_work", { tasks: reason.tasks.join(", ") })
        : t(`ineligible.${reason.type}`)
    const refusal = (reason: RefuseReason) =>
      reason.type === "ineligible"
        ? ineligible(reason.reason)
        : t(`refusal.${reason.type}`)
    return {
      refusal,
      handoff: (why) => t(`handoff.${why}`),
      error: (error) => {
        const known = parseMoveError(error)
        if (known?.type === "ineligible") return ineligible(known.reason)
        if (known?.type === "refused") return refusal(known.reason)
        if (known?.type === "stale") return t("error.stale")
        return t("error.failed", {
          message: known?.message ?? toErrorMessage(error),
        })
      },
    }
  }, [t])
}
