"use client"

import { useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import {
  AlertCircle,
  ChevronDown,
  Download,
  Loader2,
  PackagePlus,
  Puzzle,
  Stethoscope,
  Trash2,
  Wrench,
  type LucideIcon,
} from "lucide-react"

import { ReadinessRow } from "@/components/agents/readiness-row"
import { Button } from "@/components/ui/button"
import type { ReadinessFix } from "@/lib/agent-contract"
import type { AcpAgentInfo, AgentLatestRelease } from "@/lib/types"
import { cn } from "@/lib/utils"

import type { AgentRow } from "./agent-row"
import {
  getAgentChecks,
  ownCliCopy,
  PACKAGE_ACTION_FIX_KINDS,
  type AgentCheckState,
  type RunningActionKind,
  type UiCheckItem,
  type UiFixAction,
} from "./checks"

/** Which copy of a CLI Codeg starts, where that is the user's to say. */
const COPY_FIXES = {
  choose_binary: "fix.chooseBinary",
  use_managed: "fix.useManaged",
  use_automatic: "fix.useAutomatic",
} as const satisfies Partial<Record<ReadinessFix, string>>

type CopyFix = keyof typeof COPY_FIXES

/** The copies to offer: the user's own, Codeg's, or, after either choice,
 *  whichever Codeg finds. What the row above names as its fix isn't
 *  repeated. */
export function copyChoices({ agent, readiness }: AgentRow): CopyFix[] {
  if (agent.distribution_type !== "native" || !readiness) return []
  return (["choose_binary", "use_managed", "use_automatic"] as const).filter(
    (fix) => {
      if (fix === readiness.fix) return false
      if (fix === "use_managed") return readiness.source?.origin === "mine"
      return fix === "choose_binary" || Boolean(readiness.source_chosen)
    }
  )
}

export interface AgentStatusPanelProps {
  row: AgentRow
  /** What the last run of its checks found. */
  checks: AgentCheckState | undefined
  checking: boolean
  /** A release newer than the recommended one. */
  latest: AgentLatestRelease | null
  /** A fix of its readiness is running, and why the last one failed. */
  fixing: boolean
  fixError: string | null
  /** What is done to a package now, of whichever agent. */
  changing: { agentType: string; kind: RunningActionKind } | null
  /** What the last package action of this agent printed. */
  log: readonly string[]
  onFix: (fix: ReadinessFix) => void
  onCancelInstall: () => void
  onCheckFix: (fix: UiFixAction) => void
  onDiagnose: () => void
}

/** What an agent is on this computer: whether it starts, which copy and which
 *  version, what it needs, and what can be done about each. */
export function AgentStatusPanel({
  row,
  checks,
  checking,
  latest,
  fixing,
  fixError,
  changing,
  log,
  onFix,
  onCancelInstall,
  onCheckFix,
  onDiagnose,
}: AgentStatusPanelProps) {
  const t = useTranslations("AcpAgentSettings")
  const tReadiness = useTranslations("AgentReadiness")
  const { agent, readiness } = row
  const items = getAgentChecks(agent, checks, latest, ownCliCopy(readiness))
  const copies = copyChoices(row)
  return (
    <div className="space-y-2">
      {agent.description ? (
        <p className="text-xs leading-5 text-muted-foreground">
          {agent.description}
        </p>
      ) : null}
      {readiness ? (
        <ReadinessRow
          snapshot={readiness}
          name={agent.name}
          busy={fixing}
          error={fixError}
          onFix={onFix}
          onCancelInstall={onCancelInstall}
        />
      ) : null}
      <div className="flex flex-wrap items-center justify-end gap-2">
        {copies.map((fix) => (
          <Button
            key={fix}
            type="button"
            variant="outline"
            size="xs"
            disabled={fixing}
            onClick={() => onFix(fix)}
          >
            {tReadiness(COPY_FIXES[fix])}
          </Button>
        ))}
        <Button type="button" variant="outline" size="xs" onClick={onDiagnose}>
          <Stethoscope aria-hidden />
          {t("actions.diagnose")}
        </Button>
      </div>
      {checks?.error ? (
        <p
          role="alert"
          className="flex items-start gap-2 rounded-lg border border-destructive/30 bg-destructive/5 px-3 py-2 text-xs text-destructive"
        >
          <AlertCircle className="mt-0.5 size-3.5 shrink-0" aria-hidden />
          <span className="min-w-0 break-words">{checks.error}</span>
        </p>
      ) : null}
      {items.map((check) => (
        <Check
          key={check.check_id}
          agent={agent}
          check={check}
          changing={changing}
          onFix={onCheckFix}
        />
      ))}
      {checking ? (
        <p
          role="status"
          className="flex items-center gap-2 text-xs text-muted-foreground"
        >
          <Loader2 className="size-3.5 animate-spin" aria-hidden />
          {t("list.state.checking")}
        </p>
      ) : null}
      {log.length > 0 ? <InstallLog lines={log} /> : null}
    </div>
  )
}

const CHECK_TONE: Record<UiCheckItem["status"], string> = {
  pass: "text-green-600 dark:text-green-500",
  warn: "text-yellow-600 dark:text-yellow-500",
  fail: "text-red-600 dark:text-red-500",
}

function Check({
  agent,
  check,
  changing,
  onFix,
}: {
  agent: AcpAgentInfo
  check: UiCheckItem
  changing: AgentStatusPanelProps["changing"]
  onFix: (fix: UiFixAction) => void
}) {
  const footer = check.footerFixes ?? []
  // What passed says so in its heading; the rest is open until it is folded,
  // and so is a newer release there is to take.
  const [toggled, setToggled] = useState<boolean | null>(null)
  const open =
    toggled ??
    (check.status !== "pass" ||
      footer.some(({ kind }) => kind === "upgrade_latest"))
  const button = (fix: UiFixAction, index: number, className?: string) => (
    <FixButton
      key={`${fix.kind}-${index}`}
      fix={fix}
      running={
        changing?.agentType === agent.agent_type && changing.kind === fix.kind
      }
      blocked={changing !== null && PACKAGE_ACTION_FIX_KINDS.includes(fix.kind)}
      onClick={() => onFix(fix)}
      className={className}
    />
  )
  return (
    <div className="space-y-2 rounded-lg border bg-muted/20 px-3 py-2">
      <button
        type="button"
        aria-expanded={open}
        className="flex w-full items-center justify-between gap-2 rounded text-start outline-none focus-visible:ring-2 focus-visible:ring-ring/50"
        onClick={() => setToggled(!open)}
      >
        <span className="flex min-w-0 items-center gap-1.5">
          <ChevronDown
            aria-hidden
            className={cn(
              "size-3.5 shrink-0 text-muted-foreground transition-transform",
              !open && "-rotate-90 rtl:rotate-90"
            )}
          />
          <span className="truncate text-xs font-medium">{check.label}</span>
        </span>
        <span
          className={cn(
            "shrink-0 text-2xs font-semibold",
            CHECK_TONE[check.status]
          )}
        >
          {check.status.toUpperCase()}
        </span>
      </button>
      {open ? (
        <div className="flex flex-col gap-2 sm:flex-row sm:items-start sm:justify-between">
          <p className="min-w-0 text-xs leading-5 break-words text-muted-foreground">
            {check.message}
          </p>
          {check.fixes.length > 0 ? (
            <div className="flex shrink-0 flex-wrap gap-1.5 sm:max-w-56 sm:justify-end">
              {check.fixes.map((fix, index) => button(fix, index))}
            </div>
          ) : null}
        </div>
      ) : null}
      {open && footer.length > 0 ? (
        <div className="flex flex-wrap items-start justify-end gap-1.5">
          {footer.map((fix, index) =>
            button(
              fix,
              index,
              // A version can be long: it wraps rather than leaving the card.
              cn(
                "h-auto min-h-6 max-w-full shrink py-1 text-start [overflow-wrap:anywhere] whitespace-normal",
                fix.kind === "upgrade_latest" && "me-auto"
              )
            )
          )}
        </div>
      ) : null}
    </div>
  )
}

const FIX_ICON: Partial<Record<UiFixAction["kind"], LucideIcon>> = {
  download_binary: Download,
  install_npx: Download,
  install_uv: Download,
  upgrade_binary: Wrench,
  upgrade_npx: Wrench,
  upgrade_latest: Wrench,
  upgrade_system: Wrench,
  redownload_binary: Wrench,
  uninstall_binary: Trash2,
  uninstall_npx: Trash2,
  manage_opencode_plugins: Puzzle,
  custom_install: PackagePlus,
}

function FixButton({
  fix,
  running,
  blocked,
  onClick,
  className,
}: {
  fix: UiFixAction
  running: boolean
  /** Packages are changed one at a time, whichever agent's. */
  blocked: boolean
  onClick: () => void
  className?: string
}) {
  const Icon = FIX_ICON[fix.kind]
  return (
    <Button
      type="button"
      size="xs"
      variant="outline"
      disabled={blocked || ("disabled" in fix && fix.disabled === true)}
      onClick={onClick}
      className={cn(
        // Nobody has vetted that release: it wears the warning's colours.
        fix.kind === "upgrade_latest" &&
          "border-amber-500/40 bg-amber-500/10 text-amber-700 hover:bg-amber-500/20 hover:text-amber-800 dark:text-amber-300 dark:hover:text-amber-200",
        className
      )}
    >
      {running ? (
        <Loader2 className="animate-spin" aria-hidden />
      ) : Icon ? (
        <Icon aria-hidden />
      ) : null}
      {fix.label}
    </Button>
  )
}

function InstallLog({ lines }: { lines: readonly string[] }) {
  const t = useTranslations("AcpAgentSettings.list")
  const box = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const element = box.current
    if (element) element.scrollTop = element.scrollHeight
  }, [lines])
  return (
    <div
      ref={box}
      role="log"
      aria-label={t("installLog")}
      className="max-h-48 overflow-y-auto rounded-lg border bg-muted/50 p-3 font-mono text-2xs leading-relaxed break-words text-muted-foreground"
    >
      {lines.map((line, index) => (
        <div
          key={index}
          className={cn(line.startsWith("ERROR:") && "text-destructive")}
        >
          {line}
        </div>
      ))}
    </div>
  )
}
