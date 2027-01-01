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
import {
  DelegationIdentityGlyph,
  DelegationIdentityName,
} from "@/components/message/delegation-identity"
import { NameDot } from "@/components/message/name-dot"
import { useSessionViewerHost } from "@/components/message/session-viewer-host-context"
import { useTurnAgent } from "@/components/message/turn-agent-context"
import { useAgentPicks } from "@/components/message/use-agent-picks"
import { useCollabIdentity } from "@/components/message/use-collab-identity"
import { ShimmerText } from "@/components/ui/shimmer-text"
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
} from "@/lib/agent-tools"
import {
  collabAgentIsAtWork,
  collabMessage,
  collabNameKey,
  COLLAB_PARENT,
  type CollabAgent,
  type CollabAgentStatus,
  type CollabRun,
} from "@/lib/collab"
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
  if (!call?.name) return <GenericRow step={step} />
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
 *  it. One to `parent` asks for no report. */
export const TellAgentRow = memo(function TellAgentRow({
  step,
}: {
  step: ToolStep
}) {
  const t = useTranslations("Folder.chat.collab")
  const call = agentToolCall(step.part)
  const work = useAgentWork(call)
  if (!call?.name) return <GenericRow step={step} />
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

interface AgentWork {
  agent: CollabAgent | null
  run: CollabRun | null
  /** What the agent waits for the user with is answered here. */
  speaks: boolean
  /** Of a `tell_agent`: whether it arrived. */
  delivery: "delivered" | "on_its_way" | "not_delivered" | "unknown" | null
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
  const delivery = useCollabSelect(
    conversationId,
    (tree): AgentWork["delivery"] => {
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
          // What the call said, where the tree doesn't.
          if (call.status === null) return null
          return call.status === "delivered" ? "delivered" : "on_its_way"
      }
    }
  )
  return { agent, run, speaks, delivery }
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
 * An agent at a piece of work: `Codex · api-review · Payment change · GPT-6.3
 * Astra · High · 4 steps  Review the payment…  done · 1m 34s`, and under it what
 * it does now or how its report begins, the way into its conversation and,
 * while it has work left, the stop.
 * What it waits for the user with is answered here too, on the row that had
 * the last word in what it does. The panel holds what it was asked, when the
 * line cuts it short, and the whole report.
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
  /** Ahead of its name; a row with one is a message, not the agent's own. */
  lead?: string
}) {
  const t = useTranslations("Folder.chat.activity")
  const tCollab = useTranslations("Folder.chat.collab")
  const statusText = useStatusText()
  const viewerHost = useSessionViewerHost()
  const { agent, run, speaks, delivery } = work
  const identity = useCollabIdentity(agent, call.agentType)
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
  const title = lead ? null : oneLine(call.title ?? agent?.title ?? null)
  const meta = [
    ...picks,
    ...(steps > 0 ? [t("header.steps", { count: steps })] : []),
  ].join(" · ")
  const line = oneLine(words)
  const { ref: lineRef, truncated: lineCut } =
    useTruncation<HTMLSpanElement>(line)

  const wrong = call.error ?? (runStatus === "failed" ? run?.error : null)
  const report = run?.ended_at ? run.reply : null
  const outcome = previewLine(wrong || report, PREVIEW_CHARS)
  const doing = progress?.lastStep ?? (says === "" ? t("row.thinking") : says)
  const denied = run?.denied ?? []
  const isParent = collabNameKey(call.name ?? "") === COLLAB_PARENT

  const expandable =
    (line !== null && (lineCut || open)) ||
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
                <StopAgent agent={agent} />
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
      {/* What it was asked gets whatever room the rest leaves, its title and
          figures give way next, and nothing runs past the line's end. */}
      <span className="flex min-w-0 items-baseline gap-1.5 overflow-hidden">
        {lead ? (
          <span className="shrink-0 text-activity-secondary">{lead}</span>
        ) : null}
        {!isParent && identity.agentType ? (
          <>
            <DelegationIdentityName
              identity={identity}
              className="max-w-[30%] shrink-0 truncate font-semibold text-foreground"
            />
            <NameDot />
          </>
        ) : null}
        <span
          dir="auto"
          className={cn(
            "max-w-[30%] shrink-0 truncate text-foreground",
            isParent || !identity.agentType ? "font-semibold" : "font-medium"
          )}
          title={call.name ?? undefined}
        >
          {isParent ? tCollab("parent") : (agent?.name ?? call.name)}
        </span>
        {title ? (
          <>
            <NameDot />
            <span
              dir="auto"
              className="min-w-0 truncate text-foreground"
              title={title}
            >
              {title}
            </span>
          </>
        ) : null}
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

function StopAgent({ agent }: { agent: CollabAgent }) {
  const t = useTranslations("Folder.chat.subAgentOverlay")
  const { stop, stopping } = useStopCollabAgent()
  const going = stopping.has(agent.conversation_id)
  const label = t("stop", { name: agent.name })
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

/** `stop_agent`: one thin row. */
export const StopAgentRow = memo(function StopAgentRow({
  step,
}: {
  step: ToolStep
}) {
  const t = useTranslations("Folder.chat.collab")
  const call = agentToolCall(step.part)
  if (!call?.name) return <GenericRow step={step} />
  return (
    <ThinRow
      step={step}
      icon={CircleStopIcon}
      error={call.error}
      figure={call.status === "idle" ? t("wasIdle") : null}
      label={t("stopped", { name: call.name })}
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
  const { agents } = call
  return (
    <ThinRow
      step={step}
      icon={UsersIcon}
      error={call.error}
      figure={agents ? t("agentCount", { count: agents.length }) : null}
      detail={
        agents && agents.length > 0 ? (
          <ul className="space-y-1.5 px-4 py-3 text-sm">
            {agents.map((agent) => (
              <li
                key={agent.name}
                className="flex min-w-0 items-baseline gap-2"
              >
                <span
                  dir="auto"
                  className="max-w-[40%] shrink-0 truncate font-medium"
                >
                  {collabNameKey(agent.name) === COLLAB_PARENT
                    ? t("parent")
                    : agent.name}
                </span>
                <span
                  dir="auto"
                  className="min-w-0 flex-1 truncate text-activity-secondary"
                >
                  {oneLine(agent.title)}
                </span>
                <span className="activity-mono shrink-0 text-xs text-activity-secondary">
                  {agent.status ? t(`status.${agent.status}`) : null}
                  {agent.statusFor ? ` · ${agent.statusFor}` : null}
                </span>
              </li>
            ))}
          </ul>
        ) : null
      }
      label={t("listed")}
    />
  )
})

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
