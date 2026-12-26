"use client"

import { useEffect, useRef, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import {
  CircleAlert,
  CircleCheck,
  CircleX,
  Download,
  Loader2,
  PackagePlus,
  Puzzle,
  SquareTerminal,
  Stethoscope,
  Trash2,
  Wrench,
  type LucideIcon,
} from "lucide-react"

import { ReadinessRow } from "@/components/agents/readiness-row"
import { SettingCard, SettingGroup } from "@/components/shared/setting-card"
import { SettingsError } from "@/components/shared/settings-section"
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
 *  whichever Codeg finds. What the program's row names as its fix isn't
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
  const ownCopy = ownCliCopy(readiness)
  const items = getAgentChecks(agent, checks, latest, ownCopy).filter(
    ({ check_id: id, status }) => {
      // Said by the program's row already: which copy it is and its version.
      if (!readiness || status !== "pass") return true
      return id !== "native_cli" && !(id === "version_status" && ownCopy)
    }
  )
  const copies = copyChoices(row)
  const diagnose = (
    <Button type="button" variant="outline" size="xs" onClick={onDiagnose}>
      <Stethoscope aria-hidden />
      {t("actions.diagnose")}
    </Button>
  )
  return (
    <>
      <SettingGroup description={agent.description} control={diagnose}>
        <SettingCard className="empty:hidden">
          {readiness ? (
            <Item icon={SquareTerminal} tone="text-muted-foreground">
              <ReadinessRow
                snapshot={readiness}
                name={t("list.program")}
                bare
                busy={fixing}
                error={fixError}
                onFix={onFix}
                onCancelInstall={onCancelInstall}
              />
              {copies.length > 0 ? (
                <div className="mt-2 flex flex-wrap gap-1.5">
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
                </div>
              ) : null}
            </Item>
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
              className="flex items-center gap-2.5 p-3 text-xs text-muted-foreground"
            >
              <Loader2 className="size-4 animate-spin" aria-hidden />
              {t("list.state.checking")}
            </p>
          ) : null}
        </SettingCard>
        {checks?.error ? <SettingsError>{checks.error}</SettingsError> : null}
      </SettingGroup>
      {log.length > 0 ? (
        <SettingGroup title={t("list.installLog")}>
          <InstallLog lines={log} />
        </SettingGroup>
      ) : null}
    </>
  )
}

/** One row: an icon, and what it is about beside it. */
function Item({
  icon: Icon,
  tone,
  children,
}: {
  icon: LucideIcon
  tone: string
  children: ReactNode
}) {
  return (
    <div className="flex items-start gap-2.5 p-3">
      <span className="flex h-5 shrink-0 items-center">
        <Icon aria-hidden className={cn("size-4", tone)} />
      </span>
      <div className="min-w-0 flex-1">{children}</div>
    </div>
  )
}

const CHECK_ICON: Record<
  UiCheckItem["status"],
  { icon: LucideIcon; tone: string }
> = {
  pass: { icon: CircleCheck, tone: "text-emerald-600 dark:text-emerald-500" },
  warn: { icon: CircleAlert, tone: "text-amber-600 dark:text-amber-500" },
  fail: { icon: CircleX, tone: "text-destructive" },
}

/** One thing the agent needs: how it stands, and what can be done about it. */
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
  const fixes = [...check.fixes, ...(check.footerFixes ?? [])]
  return (
    <Item {...CHECK_ICON[check.status]}>
      <p className="text-sm leading-5 font-medium">{check.label}</p>
      <p className="mt-0.5 text-xs leading-5 break-words text-muted-foreground">
        {check.message}
      </p>
      {fixes.length > 0 ? (
        <div className="mt-2 flex flex-wrap gap-1.5">
          {fixes.map((fix, index) => (
            <FixButton
              key={`${fix.kind}-${index}`}
              fix={fix}
              running={
                changing?.agentType === agent.agent_type &&
                changing.kind === fix.kind
              }
              blocked={
                changing !== null && PACKAGE_ACTION_FIX_KINDS.includes(fix.kind)
              }
              onClick={() => onFix(fix)}
            />
          ))}
        </div>
      ) : null}
    </Item>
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
}: {
  fix: UiFixAction
  running: boolean
  /** Packages are changed one at a time, whichever agent's. */
  blocked: boolean
  onClick: () => void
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
        // A version can be long: it wraps rather than leaving the row.
        "h-auto min-h-6 max-w-full shrink py-0.5 text-start [overflow-wrap:anywhere] whitespace-normal",
        // Nobody has vetted that release: it wears the warning's colours.
        fix.kind === "upgrade_latest" &&
          "border-amber-500/40 bg-amber-500/10 text-amber-700 hover:bg-amber-500/20 hover:text-amber-800 dark:text-amber-300 dark:hover:text-amber-200"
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
      className="max-h-48 overflow-y-auto rounded-xl border border-border/70 bg-muted/40 p-3 font-mono text-2xs leading-relaxed break-words text-muted-foreground"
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
