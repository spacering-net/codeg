"use client"

import { useId, useState, type ReactNode } from "react"
import { ChevronDown, Plus } from "lucide-react"
import { useLocale, useTranslations } from "next-intl"

import { useSourceName } from "@/components/agents/source-picker"
import {
  canKeepAll,
  menuRow,
  SourceOptions,
  SourcePopover,
  SourcePopoverRule,
  useKeepAllHint,
} from "@/components/chat/source-menu"
import { useAgentSourceName } from "@/components/message/use-agent-source-name"
import { billingOf } from "@/components/settings/agents/sources/source-view"
import { Button } from "@/components/ui/button"
import { Checkbox } from "@/components/ui/checkbox"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import { useModelLabels } from "@/hooks/use-model-labels"
import {
  parseAgentInstanceId,
  type AgentInstanceId,
  type ConversationStop,
  type OutReason,
  type SourceSummary,
  type StopAction,
  type StopOffer,
} from "@/lib/agent-contract"
import { findSource, outCause } from "@/lib/source-label"
import type { AgentType } from "@/lib/types"
import { resetClock } from "@/lib/usage-limits/format"
import { useNow } from "@/lib/usage-limits/use-now"
import { cn } from "@/lib/utils"
import { useSources } from "@/stores/sources-store"

import { AgentOptions, type ReadyAgent } from "./agent-options"
import { ACTION_CLASS, AttentionCard } from "./attention-card"
import {
  limitWords,
  resetsAt,
  stopButtons,
  tickHolds,
  timeLeft,
  type StopButton,
  type TickedOthers,
} from "./stop-view"

/** What is ticked under the buttons; it goes with whatever is pressed. */
export interface StopChoice {
  /** Do so from now on without asking. */
  remember: boolean
  /** The others stopped here as well; `null`: only this one. */
  others: TickedOthers | null
  /** All of the conversation goes along where it can be copied. */
  keepAll?: boolean
}

export const NOTHING_TICKED: StopChoice = { remember: false, others: null }

/** Going on with another agent, which only the user does. */
export interface OtherAgents {
  /** Those that could. */
  ready: readonly ReadyAgent[]
  /** The one picked for the next message already. */
  picked: ReadyAgent | null
  /** They are about to be shown. */
  onOpen: () => void
  onPick: (option: ReadyAgent) => void
}

/** What is done with a source rather than with the stop. */
export type StopFix = "sign_in" | "change_key" | "turn_on" | "folder" | "add"

export interface StopCardProps {
  kind: AgentType
  stop: ConversationStop
  /** Why it can't go on where it was, as things are now. */
  reason: OutReason
  /** What it ran on, as far as it is known. */
  source: SourceSummary | null
  /** It was signed in to since: a sign-in whose window was closed. */
  signedIn?: boolean
  /** This client's own answer, on its way. */
  answering: StopAction | null
  /** The offer to show first, instead of the best one. */
  front?: AgentInstanceId | null
  /** Something about a source is on its way. */
  fixing: boolean
  error: string | null
  agents?: OtherAgents
  onAnswer: (action: StopAction, choice: StopChoice) => void
  onFix: (fix: StopFix, choice: StopChoice) => void
  /** Shows that offer first, with the others that could go there too. */
  onFront?: (to: AgentInstanceId) => void
}

/** The names, times and costs every state of the card is worded with. */
function useStopWords(kind: AgentType) {
  const t = useTranslations("StopCard.note")
  const locale = useLocale()
  const sourceName = useSourceName()
  const agentName = useAgentSourceName()
  const modelLabel = useModelLabels(kind)
  const now = useNow(30_000)
  const { kinds } = useSources()
  const nameOf = (id: AgentInstanceId) =>
    parseAgentInstanceId(id)?.kind === kind ? sourceName(id) : agentName(id)
  const modelName = (id: string) => modelLabel(id) ?? id
  const isPaid = ({ instance }: Pick<StopOffer, "instance">) => {
    const target = findSource(kinds, instance)
    return target !== null && billingOf(target) === "metered"
  }
  return {
    now,
    nameOf,
    modelName,
    isPaid,
    /** Whether what it costs is known: until then nobody can agree to it. */
    isKnown: ({ instance }: Pick<StopOffer, "instance">) =>
      findSource(kinds, instance) !== null,
    /** What a button does, with what else it changes: the model, the cost. */
    noted: (
      action: string,
      { model, paid }: { model?: string; paid: boolean }
    ) => {
      if (!model && !paid) return action
      const note = !model
        ? t("paid")
        : t(paid ? "modelPaid" : "model", { model: modelName(model) })
      return t("noted", { action, note })
    },
    clock: (at: string) => resetClock(Date.parse(at), now, locale),
  }
}

/**
 * A conversation stopped because what it ran on can't be used: why, and what
 * to do about it. Once it is answered, here or on another device, the same
 * card says what comes of it.
 */
export function StopCard(props: StopCardProps) {
  const { stop, answering, onAnswer } = props
  const [choice, setChoice] = useState(NOTHING_TICKED)
  if (answering) return <GoingOn kind={props.kind} answer={answering} />
  switch (stop.phase) {
    case "waiting":
      return <Waiting {...props} />
    case "taken":
      return (
        <GoingOn
          kind={props.kind}
          answer={stop.answer ?? null}
          tasks={stop.running_tasks}
          onAnswer={(action) => onAnswer(action, NOTHING_TICKED)}
        />
      )
    default:
      return (
        <AskingCard
          {...props}
          choice={choice}
          onChoice={setChoice}
          onDismiss={() => onAnswer({ type: "cancel" }, NOTHING_TICKED)}
        />
      )
  }
}

/**
 * Why a conversation can't go on where it is, and the ways to go on: stopped
 * in the middle of a turn, or before the next message is sent.
 */
export function AskingCard({
  kind,
  stop,
  reason: why,
  title,
  source,
  signedIn,
  front,
  fixing,
  error,
  note,
  agents,
  choice: given = NOTHING_TICKED,
  onChoice,
  onAnswer,
  onFix,
  onFront,
  onDismiss,
}: Omit<StopCardProps, "stop" | "answering"> & {
  stop: Pick<
    ConversationStop,
    | "conversation_id"
    | "instance"
    | "until"
    | "failure"
    | "error"
    | "offers"
    | "running_tasks"
  >
  /** Instead of the one for `reason`. */
  title?: string
  /** What follows once it is settled. */
  note?: string | null
  choice?: StopChoice
  onChoice?: (choice: StopChoice) => void
  onDismiss?: () => void
}) {
  const t = useTranslations("StopCard")
  const words = useStopWords(kind)
  const { isPaid } = words
  // None of it goes along to another agent.
  const elsewhere = Boolean(agents?.picked)
  const ticks = elsewhere ? NOTHING_TICKED : given
  const reason = outCause(why, source)
  const name = words.nameOf(stop.instance)
  const offers = [...(stop.offers ?? [])].sort(
    (a, b) => Number(b.instance === front) - Number(a.instance === front)
  )
  const [best, ...rest] = offers
  const buttons = stopButtons(
    { until: stop.until, offers },
    reason,
    source,
    words.now,
    signedIn
  )
  // Another offer in front, or other costs: they have to be ticked again.
  const ticked =
    best && ticks.others && tickHolds(ticks.others, best, isPaid(best))
      ? ticks.others
      : null
  const choice: StopChoice = { ...ticks, others: ticked }
  const others = (ticked?.refs ?? best?.others ?? []).length
  // One source or none: there is no rule to change.
  const canRemember = reason === "usage_limit" && best !== undefined
  const canKeep = canKeepAll(offers)
  const tasks = stop.running_tasks?.length ?? 0

  const titleText = () => {
    if (title) return title
    if (reason !== "usage_limit") return t(`title.${reason}`, { name })
    const limited = limitWords(stop.failure)
    const scope = stop.failure?.limit?.scope
    return t(`limit.${limited}`, {
      name,
      model: scope?.type === "model" ? words.modelName(scope.model_id) : "",
    })
  }

  const leftText = (at: string) => {
    const { days, hours, minutes } = timeLeft(at, words.now)
    if (days > 0) return t("left.days", { days })
    if (hours > 0 && minutes > 0) {
      return t("left.hoursMinutes", { hours, minutes })
    }
    return hours > 0
      ? t("left.hours", { hours })
      : t("left.minutes", { minutes })
  }

  const detail = () => {
    if (reason === "usage_limit") {
      const at = resetsAt(stop, words.now)
      if (!at) return stop.until ? t("detail.over") : null
      return t("detail.resets", {
        time: words.clock(at),
        left: leftText(at),
      })
    }
    // What the agent said, where the title alone doesn't tell the cause.
    const said =
      reason === "service_down" ||
      reason === "other" ||
      reason === "key_refused" ||
      reason === "no_key"
    return said ? (stop.failure?.message ?? null) : null
  }

  const switchText = (offer: StopOffer) => {
    const to = words.nameOf(offer.instance)
    if (ticked) {
      return words.noted(t("switch.all", { name: to, count: others + 1 }), {
        paid: ticked.paid,
      })
    }
    const form = reason === "removed" ? "use" : "switch"
    return words.noted(t(`${form}.plain`, { name: to }), {
      model: offer.model,
      paid: isPaid(offer),
    })
  }

  const textOf = (button: StopButton): string => {
    switch (button.type) {
      case "switch":
        return switchText(button.offer)
      case "wait":
        return t("wait", { time: words.clock(button.until) })
      case "retry":
        return reason === "no_balance" ? t("toppedUp") : t("retry")
      case "go_on":
        return t("goOn")
      case "sign_in":
        return t("signIn")
      case "change_key":
        return t("changeKey")
      case "turn_on":
        return t("turnOn")
      case "folder":
        return t("folder")
    }
  }

  const press = (button: StopButton) => {
    switch (button.type) {
      case "switch":
        return onAnswer(switchTo(button.offer, choice.keepAll), choice)
      case "wait":
        return onAnswer({ type: "wait" }, choice)
      case "retry":
      case "go_on":
        return onAnswer({ type: "retry" }, choice)
      default:
        return onFix(button.type, choice)
    }
  }

  const pick = (offer: StopOffer) => {
    if (ticked && onFront && !tickHolds(ticked, offer, isPaid(offer))) {
      onFront(offer.instance)
    } else onAnswer(switchTo(offer, choice.keepAll), choice)
  }

  const said = detail()
  return (
    <AttentionCard
      slot="stop-card"
      title={titleText()}
      detail={
        said || tasks > 0 || note ? (
          <>
            {said ? (
              <p className="line-clamp-3" title={said}>
                {said}
              </p>
            ) : null}
            {tasks > 0 && best ? (
              <p>{t("detail.tasksFirst", { count: tasks })}</p>
            ) : null}
            {note ? <p>{note}</p> : null}
          </>
        ) : null
      }
      error={error ?? stop.error}
      dismiss={
        onDismiss ? { label: t("dismiss"), onClick: onDismiss } : undefined
      }
      actions={
        <>
          {buttons.map((button, index) => (
            <Button
              key={button.type}
              type="button"
              size="sm"
              variant={index === 0 ? "default" : "outline"}
              className={ACTION_CLASS}
              disabled={
                fixing ||
                (button.type === "switch" && !words.isKnown(button.offer))
              }
              onClick={() => press(button)}
            >
              {textOf(button)}
            </Button>
          ))}
          <PickedAgent words={words} agents={agents} disabled={fixing} />
          {rest.length > 0 || (best && agents && agents.ready.length > 0) ? (
            <OfferMenu
              kind={kind}
              label={t("other")}
              offers={rest}
              keepAll={choice.keepAll}
              agents={agents}
              disabled={fixing}
              onPick={pick}
              onAdd={() => onFix("add", choice)}
            />
          ) : null}
          {best ? null : (
            <Button
              type="button"
              size="sm"
              variant={buttons.length === 0 ? "default" : "outline"}
              className={ACTION_CLASS}
              disabled={fixing}
              onClick={() => onFix("add", choice)}
            >
              {t("add")}
            </Button>
          )}
          {best ? null : <AgentMenu agents={agents} disabled={fixing} />}
        </>
      }
    >
      {others > 0 || canRemember || canKeep ? (
        <div className="mt-3 space-y-2">
          {canKeep ? (
            <KeepAllTick
              conversationId={stop.conversation_id}
              checked={choice.keepAll === true}
              disabled={elsewhere}
              onChange={(keepAll) => onChoice?.({ ...choice, keepAll })}
            />
          ) : null}
          {best && others > 0 ? (
            <Tick
              checked={ticked !== null}
              disabled={elsewhere}
              onChange={(tick) =>
                onChoice?.({
                  ...choice,
                  others: tick
                    ? {
                        to: best.instance,
                        refs: best.others ?? [],
                        paid: isPaid(best),
                      }
                    : null,
                })
              }
            >
              {t("alsoOthers", { count: others })}
            </Tick>
          ) : null}
          {canRemember ? (
            <Tick
              checked={choice.remember}
              disabled={elsewhere}
              onChange={(tick) => onChoice?.({ ...choice, remember: tick })}
            >
              {t("remember")}
            </Tick>
          ) : null}
        </div>
      ) : null}
    </AttentionCard>
  )
}

/** It goes on by itself; nothing keeps the person from changing their mind. */
function Waiting({
  kind,
  stop,
  fixing,
  error,
  agents,
  onAnswer,
  onFix,
}: StopCardProps) {
  const t = useTranslations("StopCard")
  const words = useStopWords(kind)
  const at = resetsAt(stop, words.now)
  const offers = stop.offers ?? []
  const [only] = offers
  const [keepAll, setKeepAll] = useState(false)
  return (
    <AttentionCard
      slot="stop-card"
      calm
      busy={at === null}
      title={
        at
          ? t("waiting.title", { time: words.clock(at) })
          : t("waiting.checking")
      }
      detail={at ? t("waiting.hint") : null}
      error={error ?? stop.error}
      actions={
        <>
          {only && offers.length === 1 ? (
            <Button
              type="button"
              size="sm"
              variant="outline"
              className={ACTION_CLASS}
              disabled={!words.isKnown(only)}
              onClick={() => onAnswer(switchTo(only, keepAll), NOTHING_TICKED)}
            >
              {words.noted(
                t("instead.plain", { name: words.nameOf(only.instance) }),
                { model: only.model, paid: words.isPaid(only) }
              )}
            </Button>
          ) : null}
          {offers.length > 1 ? (
            <OfferMenu
              kind={kind}
              label={t("instead.any")}
              offers={offers}
              keepAll={keepAll}
              disabled={fixing}
              onPick={(offer) =>
                onAnswer(switchTo(offer, keepAll), NOTHING_TICKED)
              }
              onAdd={() => onFix("add", NOTHING_TICKED)}
            />
          ) : null}
          <PickedAgent words={words} agents={agents} disabled={fixing} />
          <AgentMenu agents={agents} disabled={fixing} />
          <Button
            type="button"
            size="sm"
            variant="ghost"
            onClick={() => onAnswer({ type: "cancel" }, NOTHING_TICKED)}
          >
            {t("waiting.cancel")}
          </Button>
        </>
      }
    >
      {canKeepAll(offers) ? (
        <div className="mt-3">
          <KeepAllTick
            conversationId={stop.conversation_id}
            checked={keepAll}
            onChange={setKeepAll}
          />
        </div>
      ) : null}
    </AttentionCard>
  )
}

/** Answered, by whoever was first; what comes of it shows in the
 *  conversation. */
function GoingOn({
  kind,
  answer,
  tasks = [],
  onAnswer,
}: {
  kind: AgentType
  answer: StopAction | null
  /** Background work it waits for. */
  tasks?: readonly string[]
  onAnswer?: (action: StopAction) => void
}) {
  const t = useTranslations("StopCard.taken")
  const words = useStopWords(kind)
  if (answer?.type !== "switch") {
    return (
      <AttentionCard
        slot="stop-card"
        busy
        title={answer?.type === "retry" ? t("goingOn") : t("working")}
      />
    )
  }
  const name = words.nameOf(answer.to)
  if (tasks.length === 0 || answer.stop_background_work) {
    return (
      <AttentionCard slot="stop-card" busy title={t("switching", { name })} />
    )
  }
  return (
    <AttentionCard
      slot="stop-card"
      busy
      title={t("afterTasks", { count: tasks.length, name })}
      detail={<p className="line-clamp-2">{tasks.join(" · ")}</p>}
      actions={
        <Button
          type="button"
          size="sm"
          variant="outline"
          className={ACTION_CLASS}
          onClick={() => onAnswer?.({ ...answer, stop_background_work: true })}
        >
          {t("now")}
        </Button>
      }
    />
  )
}

/** `keepAll` as it was ticked, whatever this conversation can do: the others that
 *  go along may each be able to. */
function switchTo({ instance, model }: StopOffer, keepAll = false): StopAction {
  return {
    type: "switch",
    to: instance,
    ...(model ? { model } : {}),
    ...(keepAll ? { keep_all: true } : {}),
  }
}

/** The agent that was picked already, beside what the card offers. */
function PickedAgent({
  words,
  agents,
  disabled,
}: {
  words: ReturnType<typeof useStopWords>
  agents: OtherAgents | undefined
  disabled: boolean
}) {
  const t = useTranslations("StopCard")
  const picked = agents?.picked
  if (!picked) return null
  return (
    <Button
      type="button"
      size="sm"
      variant="outline"
      className={ACTION_CLASS}
      disabled={disabled || !words.isKnown(picked)}
      onClick={() => agents.onPick(picked)}
    >
      {words.noted(t("use.plain", { name: words.nameOf(picked.instance) }), {
        paid: words.isPaid(picked),
      })}
    </Button>
  )
}

/** The other agents, where nothing else is listed. */
function AgentMenu({
  agents,
  disabled,
}: {
  agents: OtherAgents | undefined
  disabled: boolean
}) {
  const t = useTranslations("StopCard")
  if (!agents || agents.ready.length === 0) return null
  return (
    <CardMenu
      label={t("withOtherAgent")}
      disabled={disabled}
      onOpen={agents.onOpen}
    >
      {(phone, close) => (
        <AgentOptions
          agents={agents.ready}
          phone={phone}
          onPick={(option) => {
            close()
            agents.onPick(option)
          }}
        />
      )}
    </CardMenu>
  )
}

/** What else it could go on with, each with its status and how it goes on:
 *  its agent's own first. */
function OfferMenu({
  kind,
  label,
  offers,
  keepAll,
  agents,
  disabled,
  onPick,
  onAdd,
}: {
  kind: AgentType
  label: string
  offers: readonly StopOffer[]
  keepAll?: boolean
  agents?: OtherAgents
  disabled?: boolean
  onPick: (offer: StopOffer) => void
  onAdd: () => void
}) {
  const t = useTranslations("StopCard")
  return (
    <CardMenu label={label} disabled={disabled} onOpen={agents?.onOpen}>
      {(phone, close) => (
        <>
          {offers.length > 0 ? (
            <>
              <SourceOptions
                kind={kind}
                phone={phone}
                options={offers.map((offer) => ({
                  ...offer,
                  same_model: offer.model === undefined,
                }))}
                keepAll={keepAll}
                onPick={({ instance }) => {
                  const offer = offers.find((one) => one.instance === instance)
                  close()
                  if (offer) onPick(offer)
                }}
              />
              <SourcePopoverRule />
            </>
          ) : null}
          <button
            type="button"
            className={cn(menuRow(phone), "cursor-pointer hover:bg-muted")}
            onClick={() => {
              close()
              onAdd()
            }}
          >
            <Plus aria-hidden className="size-4 text-muted-foreground" />
            <span>{t("add")}</span>
          </button>
          {agents && agents.ready.length > 0 ? (
            <>
              <SourcePopoverRule />
              <p className="px-3 py-1 text-xs leading-5 text-muted-foreground">
                {t("otherAgent")}
              </p>
              <AgentOptions
                agents={agents.ready}
                phone={phone}
                onPick={(option) => {
                  close()
                  agents.onPick(option)
                }}
              />
            </>
          ) : null}
        </>
      )}
    </CardMenu>
  )
}

/** A list that opens from a button of the card. */
function CardMenu({
  label,
  disabled,
  onOpen,
  children,
}: {
  label: string
  disabled?: boolean
  onOpen?: () => void
  children: (phone: boolean, close: () => void) => ReactNode
}) {
  const phone = useMobileUi()
  const [open, setOpen] = useState(false)
  return (
    <SourcePopover
      open={open}
      onOpenChange={(next) => {
        if (next) onOpen?.()
        setOpen(next)
      }}
      title={label}
      align="start"
      trigger={
        <Button type="button" size="sm" variant="outline" disabled={disabled}>
          {label}
          <ChevronDown className="size-3.5" aria-hidden />
        </Button>
      }
    >
      {children(phone, () => setOpen(false))}
    </SourcePopover>
  )
}

/** "Keep the whole conversation", and what that costs. */
function KeepAllTick({
  conversationId,
  ...tick
}: {
  conversationId: number
  checked: boolean
  disabled?: boolean
  onChange: (checked: boolean) => void
}) {
  const t = useTranslations("SourceMenu.keepAll")
  const hint = useKeepAllHint(conversationId)
  return (
    <Tick {...tick}>
      {t("label")}
      <span className="block opacity-80">{hint}</span>
    </Tick>
  )
}

function Tick({
  checked,
  disabled,
  onChange,
  children,
}: {
  checked: boolean
  disabled?: boolean
  onChange: (checked: boolean) => void
  children: ReactNode
}) {
  const id = useId()
  return (
    <div className="flex items-start gap-2 text-xs/5 text-muted-foreground">
      <Checkbox
        id={id}
        className="mt-0.5"
        checked={checked}
        disabled={disabled}
        onCheckedChange={(next) => onChange(next === true)}
      />
      <label
        htmlFor={id}
        className={disabled ? "opacity-50" : "cursor-pointer"}
      >
        {children}
      </label>
    </div>
  )
}
