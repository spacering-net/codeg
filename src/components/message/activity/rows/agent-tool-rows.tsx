"use client"

import { memo, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import {
  CircleStopIcon,
  Loader2Icon,
  MessageSquareShareIcon,
  SquareIcon,
  UsersIcon,
} from "lucide-react"

import { MessageResponse } from "@/components/ai-elements/message"
import { ConnectionBlockingPrompts } from "@/components/chat/connection-blocking-prompts"
import {
  CollabStatusWord,
  collabStepStatus,
} from "@/components/message/collab-status-word"
import { DelegationIdentityGlyph } from "@/components/message/delegation-identity"
import { NameDot } from "@/components/message/name-dot"
import { useSessionViewerHost } from "@/components/message/session-viewer-host-context"
import { useTurnAgent } from "@/components/message/turn-agent-context"
import { useAgentPicks } from "@/components/message/use-agent-picks"
import { useCollabSession } from "@/components/message/use-collab-session"
import { ShimmerText } from "@/components/ui/shimmer-text"
import type { DelegationIdentity } from "@/hooks/use-delegation-card-model"
import { useCollabAgentLive } from "@/hooks/use-collab-agent-live"
import { useCollabSelect } from "@/hooks/use-collab-tree"
import { useStopCollabAgent } from "@/hooks/use-stop-collab-agent"
import { useTruncation } from "@/hooks/use-truncation"
import { previewLine } from "@/lib/activity/format"
import type { StepStatus } from "@/lib/activity/types"
import {
  agentOfCall,
  agentToolCall,
  runOfCall,
  speakingMessage,
  type AgentToolCall,
  type ListedGroup,
} from "@/lib/agent-tools"
import {
  collabAgent,
  collabAgentIsAtWork,
  collabMessage,
  type CollabAgent,
  type CollabAgentStatus,
  type CollabRun,
} from "@/lib/collab"
import { getAgentLabel } from "@/lib/custom-agents"
import { coerceAgentType } from "@/lib/delegation-card"
import { cn } from "@/lib/utils"
import { ActivityRow } from "../activity-row"
import { DetailBox } from "../detail-box"
import { useDisclosure } from "../disclosure-store"
import { ProgressLine } from "../progress-line"
import { RailIcon } from "../rail-icon"
import { StatusFigure, useStatusText } from "../step-visuals"
import { useChildProgress, useChildWords } from "../use-child-progress"
import {
  formatClock,
  LIVE_CLOCK_AFTER_MS,
  useLiveElapsed,
} from "../use-live-elapsed"
import type { ToolStep } from "./explore-rows"
import { GenericRow } from "./generic-row"

/** Longest line of a report, or of what went wrong, shown under a row. */
const PREVIEW_CHARS = 240

/** `start_agent`: the agent it started, through what it was started for. */
export const StartAgentRow = memo(function StartAgentRow({
  step,
}: {
  step: ToolStep
}) {
  const call = agentToolCall(step.part)
  const work = useAgentWork(call)
  if (!call || !work.title) return <GenericRow step={step} />
  return (
    <AgentWorkRow
      step={step}
      call={call}
      work={work}
      words={call.task ?? work.agent?.task ?? null}
    />
  )
})

/** `tell_agent`: what was said to whom, whether it got there, and what came of
 *  it, unless it went to the one that started this agent. */
export const TellAgentRow = memo(function TellAgentRow({
  step,
}: {
  step: ToolStep
}) {
  const t = useTranslations("Folder.chat.collab")
  const call = agentToolCall(step.part)
  const work = useAgentWork(call)
  if (!call || !work.title) return <GenericRow step={step} />
  return (
    <AgentWorkRow
      step={step}
      call={call}
      work={work}
      words={call.message}
      lead={t("toldTo")}
    />
  )
})

type Delivery = "delivered" | "on_its_way" | "not_delivered" | "unknown"

/** How `tell_agent` begins its answer, by what became of the message. */
const DELIVERY_WORDS: ReadonlyArray<[string, Delivery]> = [
  ["Delivered.", "delivered"],
  ["On its way.", "on_its_way"],
  ["Queued:", "on_its_way"],
  ["Not delivered:", "not_delivered"],
  ["It is not known", "unknown"],
]

function deliverySaid(answer: string | null): Delivery | null {
  const said = DELIVERY_WORDS.find(([words]) => answer?.startsWith(words))
  return said?.[1] ?? null
}

/** What keeps the message, as the answer says it. */
const WHY_KEPT = /^(?:Queued|Not delivered): (.+?)(?:\. |\.?$)/s

interface AgentWork {
  identity: DelegationIdentity
  title: string
  agent: CollabAgent | null
  run: CollabRun | null
  /** What the agent waits for the user with is answered here. */
  speaks: boolean
  /** Of a `tell_agent`: whether it arrived. */
  delivery: Delivery | null
  /** Why it hasn't. */
  kept: string | null
}

function useAgentWork(call: AgentToolCall | null): AgentWork {
  const { conversationId } = useTurnAgent()
  const agent = useCollabSelect(conversationId, (tree) =>
    call ? agentOfCall(tree, conversationId, call) : null
  )
  const run = useCollabSelect(conversationId, (tree) =>
    call ? runOfCall(tree, conversationId, call) : null
  )
  const speaks = useCollabSelect(conversationId, (tree) => {
    const last = speakingMessage(tree, conversationId, agent)
    if (!last || !call) return false
    return call.tool === "start_agent"
      ? last.kind === "task"
      : last.id === call.messageId
  })
  const said = call?.tool === "tell_agent" ? deliverySaid(call.answer) : null
  // A message to a session of another tree is in none here.
  const delivery = useCollabSelect(conversationId, (tree): Delivery | null => {
    if (call?.tool !== "tell_agent") return null
    const message = collabMessage(tree, call.messageId)
    switch (message?.state) {
      case "pending":
      case "sending":
        return "on_its_way"
      case "dropped":
        return message.dropped ?? "unknown"
      case "delivered":
        return "delivered"
      default:
        return said
    }
  })
  const kept =
    said !== null && said === delivery
      ? (WHY_KEPT.exec(call?.answer ?? "")?.[1] ?? null)
      : null
  const { identity, title } = useCollabSession(agent, call ?? undefined)
  return { identity, title, agent, run, speaks, delivery, kept }
}

/** How a run came out, or how its agent stands while it is the present one. */
function statusOfRun(
  run: CollabRun | null,
  now: CollabAgentStatus | null
): CollabAgentStatus | null {
  if (!run) return null
  if (now) return now
  return run.state === "starting" ? "running" : run.state
}

function tookMs(run: CollabRun | null): number | null {
  if (!run?.ended_at) return null
  const ms = Date.parse(run.ended_at) - Date.parse(run.created_at)
  return Number.isFinite(ms) ? ms : null
}

const oneLine = (text: string | null): string | null =>
  text?.replace(/\s+/g, " ").trim() || null

/**
 * An agent at a piece of work: `Payment change · GPT-6.3 Astra · High · 4 steps
 * done · 1m 34s`, its logo in the ring, and under it what it does now or how its
 * report begins, the way into its conversation and, while it has work left, the
 * stop.
 * What it waits for the user with is answered here too, on the row that had
 * the last word in what it does. The panel holds what it was asked, and the
 * whole report.
 */
function AgentWorkRow({
  step,
  call,
  work,
  words,
  lead,
}: {
  step: ToolStep
  call: AgentToolCall
  work: AgentWork
  /** What it was asked, or told. */
  words: string | null
  /** Ahead of its title; a row with one is a message, not the agent's own. */
  lead?: string
}) {
  const t = useTranslations("Folder.chat.activity")
  const tCollab = useTranslations("Folder.chat.collab")
  const statusText = useStatusText()
  const viewerHost = useSessionViewerHost()
  const { identity, title, agent, run, speaks, delivery } = work
  const live = useCollabAgentLive(agent)
  // What it does now is this row's only while it does what this row asked.
  const present = agent !== null && agent.run_id === run?.id
  const prompts = speaks ? live.prompts : null
  const runStatus = prompts
    ? "waiting_for_user"
    : statusOfRun(run, present ? live.status : null)
  const status: StepStatus =
    runStatus && !call.error ? collabStepStatus(runStatus) : step.tool.status
  const working = speaks && runStatus === "running"
  const childConnection = working ? (agent?.connection_id ?? null) : null
  const progress = useChildProgress(childConnection)
  // Until it calls a tool there are no steps to show: what it says is, or
  // that it is thinking.
  const says = useChildWords(progress ? null : childConnection)
  const elapsed = useLiveElapsed(step.key, runStatus === "running")
  const [open, setOpen] = useDisclosure(step.key, { defaultOpen: false })
  // Those of the turns before the one it is at, and that one's.
  const steps = (run?.steps ?? 0) + (progress?.steps ?? 0)
  const picks = useAgentPicks(lead ? null : agent)
  const meta = [
    ...picks,
    ...(steps > 0 ? [t("header.steps", { count: steps })] : []),
  ].join(" · ")
  // The title stands for what it was started for, which the panel has.
  const line = lead ? oneLine(words) : null
  const { ref: lineRef, truncated: lineCut } =
    useTruncation<HTMLSpanElement>(line)

  const wrong = call.error ?? (runStatus === "failed" ? run?.error : null)
  const report = run?.ended_at ? run.reply : null
  const outcome = previewLine(wrong || report || work.kept, PREVIEW_CHARS)
  const doing = progress?.lastStep ?? (says === "" ? t("row.thinking") : says)
  const denied = run?.denied ?? []

  const expandable =
    (line === null ? !!words?.trim() : lineCut || open) ||
    !!wrong ||
    !!report ||
    denied.length > 0
  const showsAgent = !lead || speaks
  const openSession =
    agent && !agent.deleted && viewerHost
      ? () =>
          viewerHost.open({
            kind: "collab",
            conversationId: agent.conversation_id,
          })
      : null

  return (
    <ActivityRow
      stepKey={step.key}
      approval={step.tool.approval}
      status={status}
      marker={
        <RailIcon
          {...(lead
            ? { icon: MessageSquareShareIcon }
            : { glyph: <DelegationIdentityGlyph identity={identity} /> })}
          status={status}
          label={`${t("kind.agent")}, ${statusText(status)}`}
        />
      }
      expandable={expandable}
      expanded={open}
      onExpandedChange={setOpen}
      trailing={
        call.error ? (
          <StatusFigure status={status} />
        ) : delivery && (delivery !== "delivered" || !runStatus) ? (
          <span
            className={cn(
              (delivery === "not_delivered" || delivery === "unknown") &&
                "text-tone-danger"
            )}
          >
            {tCollab(`message.${delivery}`)}
          </span>
        ) : runStatus ? (
          <CollabStatusWord
            status={runStatus}
            durationMs={tookMs(run)}
            pausedUntil={present ? live.pausedUntil : null}
            clock={
              elapsed !== null && elapsed >= LIVE_CLOCK_AFTER_MS
                ? formatClock(elapsed)
                : null
            }
          />
        ) : (
          <StatusFigure status={status} />
        )
      }
      addon={
        <>
          <ProgressLine
            progress={progress}
            working={working}
            summary={outcome ?? (working ? doing : null)}
            summaryLive={!outcome}
            onOpenSession={showsAgent ? openSession : null}
            actions={
              showsAgent && present && collabAgentIsAtWork(agent) ? (
                <StopAgent agent={agent} title={title} />
              ) : null
            }
          />
          {prompts && agent?.connection_id ? (
            <div
              data-testid="collab-agent-prompts"
              className="mt-1 mb-1.5 overflow-hidden rounded-lg border border-border bg-background ws-msg-card"
            >
              <ConnectionBlockingPrompts
                connectionId={agent.connection_id}
                prompts={prompts}
                agentType={agent.agent_type}
                itemClassName="p-3"
              />
            </div>
          ) : null}
        </>
      }
      detail={() => (
        <DetailBox tone={wrong ? "danger" : "neutral"}>
          <PanelPart shown={words}>
            <p
              dir="auto"
              className="whitespace-pre-wrap break-words text-foreground/90"
            >
              {words}
            </p>
          </PanelPart>
          <PanelPart shown={wrong}>
            <p dir="auto" className="whitespace-pre-wrap break-words">
              {wrong}
            </p>
          </PanelPart>
          <PanelPart shown={report}>
            <div className="prose prose-sm max-w-none break-words dark:prose-invert">
              <MessageResponse>{report ?? ""}</MessageResponse>
            </div>
          </PanelPart>
          <PanelPart shown={denied.length > 0 ? "denied" : null}>
            <div className="mb-1 text-xs text-activity-secondary">
              {tCollab("denied")}
            </div>
            <ul className="space-y-1 text-foreground/90">
              {denied.map((what, i) => (
                <li key={i} dir="auto" className="break-words">
                  {what}
                </li>
              ))}
            </ul>
          </PanelPart>
        </DetailBox>
      )}
    >
      <span className="flex min-w-0 items-baseline gap-1.5 overflow-hidden">
        {lead ? (
          <span className="shrink-0 text-activity-secondary">{lead}</span>
        ) : null}
        <span
          dir="auto"
          className={cn(
            "truncate font-semibold text-foreground",
            lead ? "max-w-[45%] shrink-0" : "min-w-0"
          )}
          title={title}
        >
          {title}
        </span>
        {meta ? (
          <>
            <NameDot />
            <span className="min-w-0 truncate text-activity-secondary">
              {meta}
            </span>
          </>
        ) : null}
        {line ? (
          <span
            ref={lineRef}
            dir="auto"
            className="ms-1 min-w-0 flex-1 truncate text-activity-secondary"
          >
            {line}
          </span>
        ) : null}
      </span>
    </ActivityRow>
  )
}

/** One part of the panel, set off from the one above it. */
function PanelPart({
  shown,
  children,
}: {
  shown: string | null | undefined
  children: ReactNode
}) {
  if (!shown?.trim()) return null
  return (
    <div className="border-t px-4 py-3 text-sm first:border-t-0">
      {children}
    </div>
  )
}

function StopAgent({ agent, title }: { agent: CollabAgent; title: string }) {
  const t = useTranslations("Folder.chat.subAgentOverlay")
  const { stop, stopping } = useStopCollabAgent()
  const going = stopping.has(agent.conversation_id)
  const label = t("stop", { name: title })
  return (
    <button
      type="button"
      disabled={going}
      aria-label={label}
      title={label}
      onClick={() => stop(agent.conversation_id)}
      className="inline-flex size-5 shrink-0 items-center justify-center rounded-sm text-muted-foreground hover:text-destructive focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none"
    >
      {going ? (
        <span aria-hidden="true" className="inline-flex animate-spin">
          <Loader2Icon className="size-3" />
        </span>
      ) : (
        <SquareIcon aria-hidden="true" className="size-3" />
      )}
    </button>
  )
}

/** What `stop_agent` answers when there was nothing to stop. */
const HAD_NO_WORK = /^It (?:had already finished|was not working)/

/** `stop_agent`: one thin row. */
export const StopAgentRow = memo(function StopAgentRow({
  step,
}: {
  step: ToolStep
}) {
  const t = useTranslations("Folder.chat.collab")
  const call = agentToolCall(step.part)
  const { conversationId } = useTurnAgent()
  const agent = useCollabSelect(conversationId, (tree) =>
    collabAgent(tree, call?.sessionId)
  )
  const { title } = useCollabSession(agent, call ?? undefined)
  if (!call || !title) return <GenericRow step={step} />
  return (
    <ThinRow
      step={step}
      icon={CircleStopIcon}
      error={call.error}
      figure={HAD_NO_WORK.test(call.answer ?? "") ? t("wasIdle") : null}
      label={t("stopped", { name: title })}
    />
  )
})

/** `list_agents`: how many there were, and how each stood then. */
export const ListAgentsRow = memo(function ListAgentsRow({
  step,
}: {
  step: ToolStep
}) {
  const t = useTranslations("Folder.chat.collab")
  const call = agentToolCall(step.part)
  if (!call) return <GenericRow step={step} />
  const { listed, answer } = call
  const count = listed?.reduce((sum, group) => sum + group.sessions.length, 0)
  return (
    <ThinRow
      step={step}
      icon={UsersIcon}
      error={call.error}
      figure={count === undefined ? null : t("agentCount", { count })}
      detail={
        count ? (
          <div className="space-y-3 px-4 py-3 text-sm">
            {listed?.map((group) => (
              <ListedSessions key={group.kind} group={group} />
            ))}
          </div>
        ) : !listed && answer ? (
          <p
            dir="auto"
            className="whitespace-pre-wrap break-words px-4 py-3 text-sm"
          >
            {answer}
          </p>
        ) : null
      }
      label={t("listed")}
    />
  )
})

function ListedSessions({ group }: { group: ListedGroup }) {
  const t = useTranslations("Folder.chat.collab")
  return (
    <section>
      <h4 className="mb-1 text-xs text-activity-secondary">
        {t(`group.${group.kind}`)}
      </h4>
      <ul className="space-y-1.5">
        {group.sessions.map(({ id, title, agent, status, notes }) => {
          const kind = coerceAgentType(agent)
          return (
            <li key={id}>
              <div className="flex min-w-0 flex-wrap items-baseline gap-x-2">
                <span className="activity-mono shrink-0 text-xs text-activity-secondary">
                  {id}
                </span>
                <span dir="auto" className="min-w-0 break-words font-medium">
                  {title}
                </span>
                <span className="shrink-0 text-activity-secondary">
                  {kind ? getAgentLabel(kind) : agent}
                </span>
                <span
                  dir="auto"
                  className="ms-auto min-w-0 break-words text-xs text-activity-secondary"
                >
                  {status}
                </span>
              </div>
              {notes.map((note, index) => (
                <p
                  key={index}
                  dir="auto"
                  className="break-words text-xs text-activity-secondary"
                >
                  {note}
                </p>
              ))}
            </li>
          )
        })}
      </ul>
    </section>
  )
}

/** A call that only asks or orders: its words, a figure, and what went wrong
 *  or what came back in the panel. */
function ThinRow({
  step,
  icon,
  error,
  figure,
  detail = null,
  label,
}: {
  step: ToolStep
  icon: typeof UsersIcon
  error: string | null
  figure: ReactNode
  detail?: ReactNode
  label: string
}) {
  const t = useTranslations("Folder.chat.activity")
  const statusText = useStatusText()
  const [open, setOpen] = useDisclosure(step.key, { defaultOpen: false })
  const { status } = step.tool
  const live = status === "running" || status === "pending"
  return (
    <ActivityRow
      stepKey={step.key}
      approval={step.tool.approval}
      status={status}
      marker={
        <RailIcon
          icon={icon}
          status={status}
          label={`${t("kind.agent")}, ${statusText(status)}`}
        />
      }
      expandable={!!error || !!detail}
      expanded={open}
      onExpandedChange={setOpen}
      trailing={
        status === "succeeded" && figure ? (
          figure
        ) : (
          <StatusFigure status={status} />
        )
      }
      detail={() => (
        <DetailBox tone={error ? "danger" : "neutral"}>
          {error ? (
            <p
              dir="auto"
              className="whitespace-pre-wrap break-words px-4 py-3 text-sm"
            >
              {error}
            </p>
          ) : (
            detail
          )}
        </DetailBox>
      )}
    >
      <ShimmerText
        active={live}
        className={cn("font-medium", !live && "text-activity-secondary")}
      >
        {label}
      </ShimmerText>
    </ActivityRow>
  )
}
