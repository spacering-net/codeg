"use client"

import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react"
import { useTranslations } from "next-intl"
import { ActivityIcon, BanIcon, RotateCcwIcon } from "lucide-react"

import {
  DelegationIdentityGlyph,
  DelegationIdentityName,
} from "@/components/message/delegation-identity"
import {
  DelegationStatusWord,
  delegationStepStatus,
} from "@/components/message/delegation-status-badge"
import { DelegationStatusRow } from "@/components/message/delegation-status-row"
import { useSessionViewerHost } from "@/components/message/session-viewer-host-context"
import { SubAgentSessionDialog } from "@/components/message/sub-agent-session-dialog"
import {
  useDelegationCardModel,
  type DelegationCardModel,
  type DelegationCardSource,
} from "@/hooks/use-delegation-card-model"
import { useTruncation } from "@/hooks/use-truncation"
import { previewLine } from "@/lib/activity/format"
import type { ActivityStep, StepStatus } from "@/lib/activity/types"
import type { AdaptedToolCallPart } from "@/lib/adapters/ai-elements-adapter"
import { parseCodegMcpToolCall } from "@/lib/codeg-mcp-tool"
import { delegateCallTaskId, isRefusedResume } from "@/lib/delegation-card"
import {
  buildDelegationTaskRows,
  deriveBadge,
  parseStatusReport,
  parseTaskId,
  type DelegationTaskRow,
} from "@/lib/delegation-status"
import { cn } from "@/lib/utils"
import { ShimmerText } from "@/components/ui/shimmer-text"
import { useActivityRender } from "../activity-context"
import { ActivityMembers, ActivityRow, useGroupPlace } from "../activity-row"
import { DetailBox } from "../detail-box"
import { useDisclosure } from "../disclosure-store"
import { ProgressLine } from "../progress-line"
import { RailDot, RailIcon } from "../rail-icon"
import { useStatusText } from "../step-visuals"
import { useChildProgress, useChildWords } from "../use-child-progress"
import {
  formatClock,
  LIVE_CLOCK_AFTER_MS,
  useLiveElapsed,
} from "../use-live-elapsed"
import type { ToolStep } from "./explore-rows"
import { GenericRow } from "./generic-row"

/** Longest result line shown under a finished delegation. */
const RESULT_PREVIEW_CHARS = 240

/** The newest report on a task among the checks handed to its step. */
function useLatestTaskRow(
  polls: AdaptedToolCallPart[] | undefined,
  taskId: string | null
): DelegationTaskRow | undefined {
  return useMemo(() => {
    const rows = polls ? buildDelegationTaskRows(polls) : []
    return rows.find((row) => row.taskId === taskId) ?? rows[rows.length - 1]
  }, [polls, taskId])
}

/**
 * One delegation, start to finish: `Codex  #14be49e7  Update the stale
 * snapshot…  done · 1m 34s` — the task it was handed on the title line — and,
 * once it reports back, the first line of its result beside "Open
 * conversation ↗" (usable while it still runs, beside what it is doing now;
 * a skeleton holds that line only while it starts). The panel holds the whole
 * task, when the title line cuts it short. The agent's
 * `get_delegation_status` checks are rows of their own
 * (`DelegationPollsRow`); the newest says how it ended.
 */
export const DelegationRow = memo(function DelegationRow({
  step,
}: {
  step: ToolStep
}) {
  const { part } = step
  // The newest report on its task: what its step bar and result read once it
  // is no longer working — and, with nothing live or stored to go by, how it
  // ended. The polls were handed over by this call's own task id.
  const latest = useLatestTaskRow(step.laterPolls, delegateCallTaskId(part))
  const source = useMemo(
    () => ({
      parentToolUseId: part.toolCallId,
      input: part.input,
      output: part.output ?? null,
      errorText: part.errorText ?? null,
      state: part.state,
      meta: part.meta ?? null,
      laterReport: latest?.report ?? null,
    }),
    [part, latest]
  )
  const model = useDelegationCardModel(source)
  if (!model.hasModel) return <GenericRow step={step} />
  return (
    <DelegationStepRow
      step={step}
      source={source}
      model={model}
      latest={latest}
    />
  )
})

/**
 * `resume_delegation`: the interrupted sub-agent running again, drawn as the
 * delegation row itself — a ⟳ on its ring says it came back, and the panel
 * adds why it was resumed. Its own call id is never a binding key (the broker
 * re-binds the child to the original `delegate_to_agent` call), so the
 * sub-agent is found by the task id in its arguments.
 *
 * A refused resume (`not_resumable`, an unknown task) revived nothing: it
 * draws `fallback`, the workbench row that states the reason.
 */
export const DelegationResumeRow = memo(function DelegationResumeRow({
  step,
  fallback,
}: {
  step: ToolStep
  fallback: ReactNode
}) {
  const { part } = step
  const call = useMemo(
    () =>
      parseCodegMcpToolCall({
        tool: "resume_delegation",
        input: part.input,
        output: part.output,
        errorText: part.errorText,
        state: part.state,
      }),
    [part.input, part.output, part.errorText, part.state]
  )
  const latest = useLatestTaskRow(step.laterPolls, call.detail)
  // `input` stays out: a resume's `{task_id, reason}` carries none of what
  // the model parses from a delegate call's arguments.
  const source = useMemo(
    () => ({
      parentToolUseId: part.toolCallId,
      taskIdHint: call.detail,
      output: part.output ?? null,
      errorText: part.errorText ?? null,
      state: part.state,
      meta: part.meta ?? null,
      laterReport: latest?.report ?? null,
    }),
    [part, call.detail, latest]
  )
  const model = useDelegationCardModel(source)
  // A refusal still names the task's agent and child (with its real status),
  // which would pass for a sub-agent that came back — and bury the reason.
  if (!model.hasModel || isRefusedResume(part.output, part.errorText)) {
    return <>{fallback}</>
  }
  return (
    <DelegationStepRow
      step={step}
      source={source}
      model={model}
      latest={latest}
      resumed
      reason={call.reason?.trim() || null}
    />
  )
})

function DelegationStepRow({
  step,
  source,
  model,
  latest,
  resumed = false,
  reason = null,
}: {
  step: ToolStep
  source: DelegationCardSource
  model: DelegationCardModel
  latest: DelegationTaskRow | undefined
  /** A `resume_delegation`: the sub-agent came back. */
  resumed?: boolean
  /** Why it was resumed, as the agent passed it on. */
  reason?: string | null
}) {
  const t = useTranslations("Folder.chat.activity")
  const tDelegation = useTranslations("Folder.chat.delegation")
  const statusText = useStatusText()
  const viewerHost = useSessionViewerHost()
  const [dialogOpen, setDialogOpen] = useState(false)
  const status = delegationStepStatus(model.status)
  const working = status === "running" || status === "awaiting"
  // While it works, its own connection is the freshest source; the reports
  // its checks returned cover the rest (and, once it is done, say how it
  // ended).
  const liveProgress = useChildProgress(
    working ? model.childConnectionId : null
  )
  const progress = liveProgress ?? latest?.report.progress ?? null
  // Until it calls a tool there are no steps to show: what it says is, or
  // that it is thinking.
  const words = useChildWords(
    working && !progress ? model.childConnectionId : null
  )
  const [open, setOpen] = useDisclosure(step.key, { defaultOpen: false })
  // The task on the title line, as one line; the panel repeats it only when
  // that line cuts it short (and holds it while open, whatever the width).
  const taskLine = model.task?.replace(/\s+/g, " ").trim() || null
  const { ref: taskRef, truncated: taskCut } =
    useTruncation<HTMLSpanElement>(taskLine)
  const elapsed = useLiveElapsed(step.key, status === "running")

  const result =
    model.status === "ok" || model.status === "err"
      ? previewLine(latest?.report.text, RESULT_PREVIEW_CHARS)
      : null
  // While it works, what it is doing now stands where the result will be.
  const doing =
    progress?.lastStep ?? (words === "" ? t("row.thinking") : words)
  const current = working && status !== "awaiting" ? doing : null
  const summary = result ?? current ?? null
  const openSession =
    model.childConversationId != null
      ? () =>
          viewerHost
            ? viewerHost.open({ kind: "delegation", source })
            : setDialogOpen(true)
      : null
  const resumedWord = tDelegation("resumed")

  return (
    <>
      <ActivityRow
        stepKey={step.key}
        approval={step.tool.approval}
        status={status}
        marker={
          <>
            <RailIcon
              glyph={<DelegationIdentityGlyph identity={model.identity} />}
              status={status}
              label={
                resumed
                  ? `${t("kind.delegation")}, ${resumedWord}, ${statusText(status)}`
                  : `${t("kind.delegation")}, ${statusText(status)}`
              }
            />
            {resumed ? (
              <span
                aria-hidden="true"
                title={resumedWord}
                data-testid="delegation-resumed-mark"
                className="absolute -bottom-1 -end-1.5 flex size-3 items-center justify-center rounded-full border border-activity-ring-done bg-background"
              >
                <RotateCcwIcon className="size-2 text-muted-foreground" />
              </span>
            ) : null}
          </>
        }
        expandable={(taskLine !== null && (taskCut || open)) || !!reason}
        expanded={open}
        onExpandedChange={setOpen}
        trailing={
          <DelegationStatusWord
            status={model.status}
            errorCode={model.errorCode}
            pausedUntil={model.pausedUntil}
            durationMs={latest?.report.durationMs ?? null}
            clock={
              elapsed !== null && elapsed >= LIVE_CLOCK_AFTER_MS
                ? formatClock(elapsed)
                : null
            }
          />
        }
        addon={
          <ProgressLine
            progress={progress}
            working={status === "running"}
            summary={summary}
            summaryLive={!result}
            onOpenSession={openSession}
          />
        }
        detail={() => (
          <DetailBox tone="neutral">
            {model.task ? (
              <p
                dir="auto"
                className="whitespace-pre-wrap break-words px-4 py-3 text-sm text-foreground/90"
              >
                {model.task}
              </p>
            ) : null}
            {reason ? (
              // The interruption context the agent passed into the child's
              // continuation prompt, exactly as sent — an argument being
              // audited, so plain text and not Markdown.
              <div
                className={cn("px-4 py-3", model.task && "border-t")}
                data-testid="delegation-resume-reason"
              >
                <div className="mb-1 text-xs text-activity-secondary">
                  {tDelegation("resumeReasonLabel")}
                </div>
                <p
                  dir="auto"
                  className="whitespace-pre-wrap break-words text-sm text-foreground/90"
                >
                  {reason}
                </p>
              </div>
            ) : null}
          </DetailBox>
        )}
      >
        {/* The task gets whatever room the rest leaves (it is all in the
            panel), the step count gives way next, and nothing runs past the
            line's end. */}
        <span className="flex min-w-0 items-baseline gap-2 overflow-hidden">
          <DelegationIdentityName
            identity={model.identity}
            className="max-w-[60%] shrink-0 truncate font-semibold text-foreground"
          />
          {model.taskId ? (
            <span
              className="shrink-0 font-mono text-[0.8125rem] text-activity-secondary"
              title={model.taskId}
              dir="ltr"
            >
              #{model.taskId.slice(0, 8)}
            </span>
          ) : null}
          {progress && progress.steps > 0 ? (
            // Pulled in by the space after its dot, so the dot sits centred
            // between the id and the count.
            <span className="-ms-1 min-w-0 truncate text-activity-secondary">
              {`· ${t("header.steps", { count: progress.steps })}`}
            </span>
          ) : null}
          {taskLine ? (
            <span
              ref={taskRef}
              dir="auto"
              className="min-w-0 flex-1 truncate text-activity-secondary"
            >
              {taskLine}
            </span>
          ) : null}
        </span>
      </ActivityRow>
      {viewerHost == null && model.childConversationId != null ? (
        <SubAgentSessionDialog
          open={dialogOpen}
          onOpenChange={setDialogOpen}
          childConversationId={model.childConversationId}
          childConnectionId={model.childConnectionId}
          identity={model.identity}
        />
      ) : null}
    </>
  )
}

type BadgeStatus = DelegationTaskRow["badge"]["status"]

/** A delegation's checks, as the status rows that carry their results and any
 *  pending decision. `onStatusChange` hears what each row shows and
 *  `onOpenChange` whether its panel is open, keyed by row. */
function PollRows({
  rows,
  onStatusChange,
  onOpenChange,
}: {
  rows: DelegationTaskRow[]
  onStatusChange: (key: string, status: BadgeStatus | null) => void
  onOpenChange: (key: string, open: boolean) => void
}) {
  return (
    <div className="space-y-0.5">
      {rows.map((row) => (
        <PollRow
          key={row.key}
          row={row}
          onStatusChange={onStatusChange}
          onOpenChange={onOpenChange}
        />
      ))}
    </div>
  )
}

function PollRow({
  row,
  onStatusChange,
  onOpenChange,
  variant,
}: {
  row: DelegationTaskRow
  onStatusChange: (key: string, status: BadgeStatus | null) => void
  onOpenChange: (key: string, open: boolean) => void
  variant?: "main" | "child"
}) {
  const report = useCallback(
    (status: BadgeStatus) => onStatusChange(row.key, status),
    [onStatusChange, row.key]
  )
  const reportOpen = useCallback(
    (open: boolean) => onOpenChange(row.key, open),
    [onOpenChange, row.key]
  )
  // Gone (its group folded), the row says nothing more: what it said last
  // goes with it, so the group reads its polls — newer ones too — again.
  useEffect(
    () => () => {
      onStatusChange(row.key, null)
      onOpenChange(row.key, false)
    },
    [onStatusChange, onOpenChange, row.key]
  )
  return (
    <DelegationStatusRow
      kind="status"
      taskId={row.taskId}
      report={row.report}
      badge={row.badge}
      results={row.results}
      runningConfirmed={row.runningConfirmed}
      latestPollId={row.latestPollId}
      onStatusChange={report}
      onOpenChange={reportOpen}
      variant={variant}
    />
  )
}

function pollsStatus(statuses: BadgeStatus[]): StepStatus {
  if (statuses.includes("waiting")) return "awaiting"
  if (statuses.includes("running")) return "running"
  if (statuses.includes("err")) return "failed"
  return "succeeded"
}

type PollsStep = Extract<ActivityStep, { type: "delegation-polls" }>

/**
 * The agent's checks on its delegations: a thin `Waiting for task #… result
 * done · 1m 34s` row per task, which keeps the decision a waiting sub-agent
 * needs answered. Checks on more than one task fold into a group
 * (`DelegationPollsGroup`), as a run of commands does.
 */
export const DelegationPollsRow = memo(function DelegationPollsRow({
  step,
  followed = false,
}: {
  step: PollsStep
  /** Something follows the checks in the reply: a row, or the answer. */
  followed?: boolean
}) {
  const t = useTranslations("Folder.chat.activity")
  const statusText = useStatusText()
  const rows = useMemo(() => buildDelegationTaskRows(step.polls), [step.polls])
  // What each row shows, which the live sub-agent can override (parked on
  // the user under a still-spinning re-poll, or answered since): the rail
  // follows the rows, not the polls alone.
  const [shown, setShown] = useState<ReadonlyMap<string, BadgeStatus>>(
    () => new Map()
  )
  // `null`: the row is no longer drawn, and its polls speak for it again.
  const onStatusChange = useCallback(
    (key: string, status: BadgeStatus | null) => {
      setShown((prev) => {
        if (status === null) {
          if (!prev.has(key)) return prev
          const next = new Map(prev)
          next.delete(key)
          return next
        }
        return prev.get(key) === status ? prev : new Map(prev).set(key, status)
      })
    },
    []
  )
  // Which rows have their panel open: as the last row, the rail runs beside an
  // open one.
  const [openKeys, setOpenKeys] = useState<ReadonlySet<string>>(() => new Set())
  const onOpenChange = useCallback((key: string, open: boolean) => {
    setOpenKeys((prev) => {
      if (prev.has(key) === open) return prev
      const next = new Set(prev)
      if (open) next.add(key)
      else next.delete(key)
      return next
    })
  }, [])
  if (rows.length === 0) return null
  const status = pollsStatus(
    rows.map((row) => shown.get(row.key) ?? row.badge.status)
  )
  if (rows.length > 1) {
    return (
      <DelegationPollsGroup
        stepKey={step.key}
        rows={rows}
        shown={shown}
        status={status}
        followed={followed}
        onStatusChange={onStatusChange}
        onOpenChange={onOpenChange}
      />
    )
  }
  return (
    <PollsLi
      stepKey={step.key}
      status={status}
      // Only rows still drawn count: one that went away open never said it
      // closed.
      open={rows.some((row) => openKeys.has(row.key))}
    >
      <RailIcon
        icon={ActivityIcon}
        status={status}
        label={`${t("kind.delegation")}, ${statusText(status)}`}
      />
      <PollRows
        rows={rows}
        onStatusChange={onStatusChange}
        onOpenChange={onOpenChange}
      />
    </PollsLi>
  )
})

/**
 * "Waited for results of 5 tasks · done": the checks on several delegations,
 * one member row per task. Like a group of commands, it lists them as they
 * run while the reply is written and slides shut once the reply has moved
 * past it; reopened later it starts folded.
 */
function DelegationPollsGroup({
  stepKey,
  rows,
  shown,
  status,
  followed,
  onStatusChange,
  onOpenChange,
}: {
  stepKey: string
  rows: DelegationTaskRow[]
  shown: ReadonlyMap<string, BadgeStatus>
  status: StepStatus
  followed: boolean
  onStatusChange: (key: string, status: BadgeStatus | null) => void
  onOpenChange: (key: string, open: boolean) => void
}) {
  const t = useTranslations("Folder.chat.activity")
  const statusText = useStatusText()
  const { isStreaming } = useActivityRender()
  const live = status === "running"
  const awaiting = status === "awaiting"
  const ended = followed && !live && !awaiting
  const { going } = useGroupPlace(followed)
  const [open, setOpen] = useDisclosure(`group:${stepKey}`, {
    defaultOpen: isStreaming && !ended,
  })
  // What a row shows: as it last said, or as its polls say.
  const statusOf = (row: DelegationTaskRow): BadgeStatus =>
    shown.get(row.key) ?? row.badge.status
  const failures = rows.filter((row) => statusOf(row) === "err").length
  const allDone = rows.every((row) => statusOf(row) === "ok")
  const renderMember = (row: DelegationTaskRow) => (
    <PollMember
      stepKey={stepKey}
      row={row}
      status={statusOf(row)}
      onStatusChange={onStatusChange}
      onOpenChange={onOpenChange}
    />
  )

  return (
    <ActivityRow
      stepKey={stepKey}
      status={status}
      marker={
        <RailIcon
          icon={ActivityIcon}
          status={status}
          label={`${t("kind.delegation")}, ${statusText(status)}`}
        />
      }
      expandable
      expanded={open}
      onExpandedChange={setOpen}
      slideShut={isStreaming && ended}
      trailing={
        failures > 0 ? (
          <span className="text-tone-danger">
            {t("metric.someFailed", { count: failures })}
          </span>
        ) : awaiting ? (
          <span className="text-tone-warning">{t("metric.needsYou")}</span>
        ) : allDone ? (
          t("metric.done")
        ) : null
      }
      detail={() => (
        <ActivityMembers
          foot={{
            working: going,
            after: "dot",
            motionScope: stepKey,
            what: t("header.tasks", { count: rows.length }),
            onFold: () => setOpen(false),
          }}
          members={rows}
          renderMember={renderMember}
        />
      )}
    >
      <ShimmerText
        active={live}
        className={cn("font-medium", !live && "text-activity-secondary")}
      >
        {live || awaiting
          ? t("row.waitingTasks", { count: rows.length })
          : t("row.waitedTasks", { count: rows.length })}
      </ShimmerText>
    </ActivityRow>
  )
}

/** One task's checks inside a group: its status row on a dot of the group's
 *  dashed rail. */
function PollMember({
  stepKey,
  row,
  status,
  onStatusChange,
  onOpenChange,
}: {
  stepKey: string
  row: DelegationTaskRow
  status: BadgeStatus
  onStatusChange: (key: string, status: BadgeStatus | null) => void
  onOpenChange: (key: string, open: boolean) => void
}) {
  const [open, setOpen] = useState(false)
  const reportOpen = useCallback(
    (key: string, next: boolean) => {
      setOpen(next)
      onOpenChange(key, next)
    },
    [onOpenChange]
  )
  const stepStatus = badgeStepStatus(status)
  return (
    <li
      className="activity-child"
      data-marker="dot"
      data-status={stepStatus}
      data-step-key={`${stepKey}:${row.key}`}
      // As the last row it runs the dashed rail beside its open panel.
      data-body={open ? "" : undefined}
    >
      <span className="activity-marker absolute start-[0.3125rem] top-[0.6875rem] flex size-1.5 items-center justify-center">
        <RailDot
          className={cn(
            stepStatus === "failed" && "bg-tone-danger",
            stepStatus === "awaiting" && "bg-tone-warning",
            stepStatus === "running" && "animate-pulse bg-foreground/60"
          )}
        />
      </span>
      <div className="min-w-0">
        <PollRow
          row={row}
          onStatusChange={onStatusChange}
          onOpenChange={reportOpen}
          variant="child"
        />
      </div>
    </li>
  )
}

function badgeStepStatus(status: BadgeStatus): StepStatus {
  switch (status) {
    case "waiting":
      return "awaiting"
    case "running":
    case "starting":
      return "running"
    case "err":
      return "failed"
    default:
      return "succeeded"
  }
}

/** `cancel_delegation`: one thin status row, like a check. */
export const DelegationCancelRow = memo(function DelegationCancelRow({
  part,
  stepKey,
}: {
  part: AdaptedToolCallPart
  stepKey: string
}) {
  const t = useTranslations("Folder.chat.activity")
  const statusText = useStatusText()
  const report = useMemo(
    () => parseStatusReport(part.output ?? null, part.errorText ?? null),
    [part.output, part.errorText]
  )
  const taskId = parseTaskId(part.input) ?? report.taskId
  const badge = deriveBadge("cancel", report, part.state, !!part.errorText)
  const [open, setOpen] = useState(false)
  const status: StepStatus =
    badge.status === "err"
      ? "failed"
      : badge.status === "running" || badge.status === "starting"
        ? "running"
        : "succeeded"
  return (
    <PollsLi stepKey={stepKey} status={status} open={open}>
      <RailIcon
        icon={BanIcon}
        status={status}
        label={`${t("kind.delegation")}, ${statusText(status)}`}
      />
      <DelegationStatusRow
        kind="cancel"
        taskId={taskId}
        report={report}
        badge={badge}
        onOpenChange={setOpen}
      />
    </PollsLi>
  )
})

function PollsLi({
  stepKey,
  status,
  open,
  children,
}: {
  stepKey: string
  status: StepStatus
  /** A row's panel is open: as the last row, the rail runs beside it. */
  open: boolean
  children: [React.ReactNode, React.ReactNode]
}) {
  const [marker, body] = children
  return (
    <li
      className="activity-item"
      data-marker="ring"
      data-status={status}
      data-step-key={stepKey}
      data-body={open ? "" : undefined}
    >
      <span className="activity-marker absolute start-0 top-1 flex size-5 items-center justify-center">
        {marker}
      </span>
      <div className="min-w-0">{body}</div>
    </li>
  )
}
