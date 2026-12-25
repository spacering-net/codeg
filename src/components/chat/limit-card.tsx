"use client"

/**
 * Under a turn that ended on a usage limit: which limit, when it resets, and
 * the accounts that can take the turn over, if there is any. "Switch to
 * {account} and continue" is `ContinueFailedTurn`: it works while that attempt
 * is still the conversation's last one, which the backend decides. "Stay on
 * this account" keeps a usage limit from moving the conversation at all; the
 * move dialog shows it and undoes it.
 */

import { useCallback, useMemo, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { ChevronDown, Gauge, Loader2 } from "lucide-react"
import { create } from "zustand"

import {
  AgentInstanceLabel,
  useAgentInstances,
} from "@/components/agents/instance-picker"
import {
  backgroundWorkOf,
  canTake,
  defaultTarget,
  ineligibleReason,
  standInAccounts,
  useAccountName,
  useMovePlans,
  useMoveWords,
  type MovePlanRead,
} from "@/components/chat/move-accounts"
import { useLimitText } from "@/components/chat/relay-notice"
import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import {
  parseMoveError,
  type AgentInstanceId,
  type LimitHit,
  type Timestamp,
  type TurnId,
} from "@/lib/agent-contract"
import {
  setConversationStayOnAccount,
  switchConversationInstance,
} from "@/lib/api/conversation-move"
import { toErrorMessage } from "@/lib/app-error"
import type { AgentType } from "@/lib/types"
import { useNow } from "@/lib/usage-limits/use-now"
import { registerBackendScopedStoreReset } from "@/stores/backend-scoped-store-reset"
import type { ClientTranscript } from "@/stores/conversation-runtime/transcript"

/** The turn a card is about, and the limit it hit. */
export interface LimitedTurn {
  turnId: TurnId
  attempt: number
  limit: LimitHit | null
  resetsAt: Timestamp | null
}

/**
 * The turn to offer a continuation for: the transcript's last one, when it
 * ended on a usage limit of the account the session still runs on, and a live
 * connection could go on with it. `awaitingSend`: a message is on its way, so
 * another turn is about to take its place.
 */
export function limitedTurnOf(
  transcript: ClientTranscript | null | undefined,
  awaitingSend: boolean
): LimitedTurn | null {
  if (!transcript || transcript.connectionId === null || awaitingSend) {
    return null
  }
  const turn = transcript.turns[transcript.turns.length - 1]
  if (!turn?.stop_reason || turn.stop_reason === "cancelled") return null
  const failure = turn.failure
  if (failure?.class !== "usage_limit") return null
  const limit = failure.limit ?? null
  const binding = transcript.session.credential_binding
  // Moved off that account since: the limit is not this session's any more.
  if (limit && binding && limit.credential_binding !== binding) return null
  return {
    turnId: turn.turn_id,
    attempt: turn.attempt,
    limit,
    resetsAt: failure.reset_at ?? null,
  }
}

/** What became of one attempt's card. Outlives the card itself: the list
 *  unmounts it when it scrolls away. */
type CardState =
  | { step: "moving"; to: AgentInstanceId }
  /** `to` stays the account on offer: trying again means that one. */
  | { step: "failed"; to: AgentInstanceId; message: string }
  /** The new session waits for the next message. */
  | { step: "pending"; to: AgentInstanceId }
  /** The attempt is no longer the conversation's last. */
  | { step: "gone" }
  /** The person stays on this account. */
  | { step: "kept" }
  /** It went on. */
  | { step: "closed" }

const useLimitCardStore = create<{ cards: Record<string, CardState> }>(() => ({
  cards: {},
}))

/** Every card as new (another backend, or a test). */
export function resetLimitCards(): void {
  useLimitCardStore.setState({ cards: {} })
}

registerBackendScopedStoreReset(resetLimitCards)

export interface LimitCardProps {
  /** The saved conversation. */
  conversationId: number
  agentType: AgentType
  /** The account it runs on. */
  account: AgentInstanceId
  turn: LimitedTurn
  /** Codeg is moving it already (an automatic switch). */
  relaying: boolean
  /** Changes with what decides whether it can move (its open requests), so
   *  the accounts are checked again. */
  revision: number
}

export function LimitCard({
  conversationId,
  agentType,
  account,
  turn,
  relaying,
  revision,
}: LimitCardProps) {
  const t = useTranslations("UsageLimitRelay")
  const tMove = useTranslations("ConversationMove")
  const tUsage = useTranslations("UsageLimits")
  const nameOf = useAccountName()
  const words = useMoveWords()
  const limitText = useLimitText()
  const now = useNow(60_000)
  const route = useOptionalWorkbenchRoute()
  const { instances } = useAgentInstances()
  const accounts = useMemo(
    () => standInAccounts(agentType, instances, account),
    [account, agentType, instances]
  )
  const cardKey = `${conversationId}:${turn.turnId}:${turn.attempt}`
  const card = useLimitCardStore((state) => state.cards[cardKey])
  const setCard = useCallback(
    (next: CardState) =>
      useLimitCardStore.setState((state) => ({
        cards: { ...state.cards, [cardKey]: next },
      })),
    [cardKey]
  )
  // Settled one way or another: nothing left to check the accounts for.
  const settled =
    card !== undefined && card.step !== "moving" && card.step !== "failed"
  const ids = useMemo(() => accounts.map((choice) => choice.id), [accounts])
  const { plans, reload } = useMovePlans(
    settled ? null : conversationId,
    ids,
    revision
  )

  const continueOn = async (to: AgentInstanceId) => {
    const current = useLimitCardStore.getState().cards[cardKey]
    if (current && current.step !== "failed") return
    setCard({ step: "moving", to })
    try {
      const outcome = await switchConversationInstance({
        conversation_id: conversationId,
        instance_id: to,
        action: {
          type: "continue_failed_turn",
          turn_id: turn.turnId,
          attempt: turn.attempt,
        },
      })
      setCard(outcome.pending ? { step: "pending", to } : { step: "closed" })
    } catch (error) {
      if (parseMoveError(error)?.type === "stale") {
        setCard({ step: "gone" })
        return
      }
      setCard({ step: "failed", to, message: words.error(error) })
      reload()
    }
  }

  const stay = async (offered: AgentInstanceId) => {
    setCard({ step: "kept" })
    try {
      await setConversationStayOnAccount(conversationId, true)
    } catch (error) {
      // Not kept there: the choice is still open.
      setCard({
        step: "failed",
        to: offered,
        message: tMove("stay.failed", { message: toErrorMessage(error) }),
      })
    }
  }

  if (card?.step === "closed") return null

  const resets =
    turn.resetsAt && Date.parse(turn.resetsAt) > now ? turn.resetsAt : undefined
  const headline = limitText(
    {
      account,
      kind: turn.limit?.kind,
      window: turn.limit?.window_id,
      model:
        turn.limit?.scope.type === "model" ? turn.limit.scope.model_id : null,
      resetsAt: resets,
    },
    now
  )

  if (card?.step === "gone" || card?.step === "pending") {
    return (
      <CardFrame label={t("cardLabel")} headline={headline}>
        <p role="status" className="mt-1 text-xs text-muted-foreground">
          {card.step === "gone"
            ? t("gone")
            : t("pending", { account: nameOf(card.to) })}
        </p>
      </CardFrame>
    )
  }

  const viewLimits = route ? (
    <Button
      size="sm"
      variant="ghost"
      onClick={() => route.setRoute("usageLimits")}
    >
      {tUsage("viewLimits")}
    </Button>
  ) : null

  // Nothing to switch to, or the person stays: the limit and its reset only.
  if (accounts.length === 0 || card?.step === "kept") {
    return (
      <CardFrame label={t("cardLabel")} headline={headline}>
        {viewLimits ? <div className="mt-2">{viewLimits}</div> : null}
      </CardFrame>
    )
  }

  // An account the person went for stays the one on offer, even when it
  // can't take the conversation any more: another one is theirs to choose.
  const chosen = card?.to ?? null
  const primary = chosen ?? (defaultTarget(accounts, plans) ?? accounts[0]!).id
  const others = accounts.filter((choice) => choice.id !== primary)
  const gone = others.length === accounts.length
  const read = plans.get(primary)
  const busy = relaying || card?.step === "moving"
  const enabled = !busy && !gone && canTake(read)
  const refusal = busy
    ? null
    : gone
      ? tMove("plan.gone")
      : read && !canTake(read)
        ? chosen || accounts.length === 1 || ineligibleReason(read)
          ? refusalOf(read, words)
          : t("noneReady")
        : null

  return (
    <CardFrame label={t("cardLabel")} headline={headline}>
      {refusal ? (
        <p className="mt-1 text-xs text-muted-foreground">{refusal}</p>
      ) : (
        <PlanNote read={read} words={words} />
      )}
      <div className="mt-3 flex flex-wrap items-center gap-2">
        <Button
          size="sm"
          className="h-auto min-h-8 whitespace-normal text-start"
          disabled={!enabled}
          onClick={() => void continueOn(primary)}
        >
          {busy ? <Loader2 className="size-3.5 animate-spin" /> : null}
          {busy
            ? t("continuing")
            : t("switchAndContinue", { account: nameOf(primary) })}
        </Button>
        {others.length > 0 ? (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button size="sm" variant="outline" disabled={busy}>
                {t("otherAccounts")}
                <ChevronDown className="size-3.5" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="start" className="max-w-80">
              {others.map((choice) => {
                const other = plans.get(choice.id)
                const note = canTake(other)
                  ? handoffOf(other, words)
                  : other
                    ? refusalOf(other, words)
                    : null
                return (
                  <DropdownMenuItem
                    key={choice.id}
                    disabled={!canTake(other)}
                    onSelect={() => void continueOn(choice.id)}
                  >
                    <span className="flex min-w-0 flex-col gap-0.5">
                      <AgentInstanceLabel choice={choice} />
                      {note ? (
                        <span className="text-xs text-muted-foreground">
                          {note}
                        </span>
                      ) : null}
                    </span>
                  </DropdownMenuItem>
                )
              })}
            </DropdownMenuContent>
          </DropdownMenu>
        ) : null}
        <Button
          size="sm"
          variant="ghost"
          disabled={busy}
          onClick={() => void stay(primary)}
        >
          {t("stay")}
        </Button>
        {viewLimits}
      </div>
      {card?.step === "failed" && card.message !== refusal ? (
        <p role="alert" className="mt-2 text-xs text-destructive">
          {card.message}
        </p>
      ) : null}
    </CardFrame>
  )
}

function CardFrame({
  label,
  headline,
  children,
}: {
  label: string
  headline: string
  children: ReactNode
}) {
  return (
    <div
      role="group"
      aria-label={label}
      data-testid="limit-card"
      className="mt-3 rounded-xl border border-border/70 bg-card/95 p-3 shadow-sm"
    >
      <div className="flex items-start gap-1.5 text-sm font-medium">
        <Gauge
          className="mt-0.5 size-4 shrink-0 text-tone-warning"
          aria-hidden="true"
        />
        <span className="min-w-0 wrap-break-word">{headline}</span>
      </div>
      {children}
    </div>
  )
}

type Words = ReturnType<typeof useMoveWords>

function refusalOf(read: MovePlanRead | undefined, words: Words) {
  return read?.state === "ready" && read.plan.type === "refuse"
    ? words.refusal(read.plan.reason)
    : null
}

function handoffOf(read: MovePlanRead | undefined, words: Words) {
  return read?.state === "ready" && read.plan.type === "fresh_with_handoff"
    ? words.handoff(read.plan.why)
    : null
}

/** What going on there costs: a new session, or work that stops. */
function PlanNote({
  read,
  words,
}: {
  read: MovePlanRead | undefined
  words: Words
}) {
  const t = useTranslations("ConversationMove")
  const tasks = backgroundWorkOf(read)
  const note = tasks
    ? t("background.stops", { tasks: tasks.join(", ") })
    : handoffOf(read, words)
  return note ? (
    <p className="mt-1 text-xs text-muted-foreground">{note}</p>
  ) : null
}
