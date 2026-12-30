"use client"

import {
  useEffect,
  useRef,
  useState,
  type ComponentProps,
  type ReactNode,
} from "react"
import { useFormatter, useTranslations } from "next-intl"
import {
  ArrowUp,
  BookOpen,
  CircleAlert,
  CircleCheck,
  CircleX,
  Download,
  FolderOpen,
  Loader2,
  Package,
  PackageCheck,
  PackagePlus,
  Power,
  Puzzle,
  RefreshCw,
  RotateCcw,
  Stethoscope,
  Trash2,
  Undo2,
  Wrench,
  X,
  type LucideIcon,
} from "lucide-react"

import {
  readinessAdvisoryText,
  readinessFixLabel,
  readinessSourceText,
  readinessStatusText,
} from "@/components/agents/readiness-row"
import { CopyButton } from "@/components/settings/agents/install/copy-button"
import { failureReason } from "@/components/settings/agents/install/install-model"
import { SettingCard, SettingGroup } from "@/components/shared/setting-card"
import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import { Switch } from "@/components/ui/switch"
import type { ReadinessFix } from "@/lib/agent-contract"
import type { AgentLatestRelease } from "@/lib/types"
import { cn } from "@/lib/utils"

import {
  isFirstInstall,
  programAction,
  type AgentRow,
  type AgentRowAction,
} from "./agent-row"
import {
  getAgentChecks,
  isInstallUnused,
  ownCliCopy,
  type AgentCheckState,
  type RunningActionKind,
  type UiCheckItem,
  type UiFixAction,
  type VersionCheck,
} from "./checks"
import { useProgramText } from "./row-text"

const COPY_FIXES = ["choose_binary", "use_managed", "use_automatic"] as const

type CopyFix = (typeof COPY_FIXES)[number]

/** The copies of a CLI to offer, where which one Codeg starts is the user's to
 *  say: their own, Codeg's, or, after either choice, whichever it finds. */
export function copyChoices({
  agent,
  readiness,
}: Pick<AgentRow, "agent" | "readiness">): CopyFix[] {
  if (agent.distribution_type !== "native" || !readiness) return []
  return COPY_FIXES.filter((fix) => {
    if (fix === "use_managed") return readiness.source?.origin === "mine"
    return fix === "choose_binary" || Boolean(readiness.source_chosen)
  })
}

export interface AgentVersionPanelProps {
  row: AgentRow
  /** What the last run of its checks found. */
  checks: AgentCheckState | undefined
  checking: boolean
  /** A release newer than the recommended one. */
  latest: AgentLatestRelease | null
  /** The fix of its readiness that is running, and why the last one failed. */
  fixing: ReadinessFix | null
  fixError: string | null
  /** What this page does to its package now. */
  doing: RunningActionKind | null
  /** What the last install, upgrade or removal of it printed. */
  log: readonly string[]
  onEnable: (enabled: boolean) => void
  onAct: (action: AgentRowAction) => void
  onFix: (fix: ReadinessFix) => void
  onCheckFix: (fix: UiFixAction) => void
  onRecheck: () => void
  onDiagnose: () => void
}

/** Said by the program's own row. */
const PROGRAM_CHECKS = ["native_cli", "system_cli"]
/** Nothing to say of before there is a program. */
const INSTALLED_CHECKS = ["binary_cached"]

/** What an agent is on this computer: whether it is used, which version there
 *  is and which copy, what it needs, and what can be done about each. What is
 *  as it should be isn't listed.
 *
 *  While something is done to it only the button for that turns: how far it is
 *  is the last line of the log, and the rest stays as it was. */
export function AgentVersionPanel({
  row,
  checks,
  checking,
  latest,
  fixing,
  fixError,
  doing,
  log,
  onEnable,
  onAct,
  onFix,
  onCheckFix,
  onRecheck,
  onDiagnose,
}: AgentVersionPanelProps) {
  const t = useTranslations("AcpAgentSettings")
  const textOf = useProgramText()
  const { agent, newer, program, queued, readiness, settled } = row
  const there = settled?.type !== "not_installed"
  // The first look says that it is one; later ones only where they were asked
  // for, not after everything that was done.
  const looking = row.busy || checking
  const [asked, setAsked] = useState(false)
  if (asked && !looking) setAsked(false)
  const now = queued
    ? t("list.state.queued")
    : program?.type === "installing" || program?.type === "removing"
      ? textOf(program, newer)
      : null
  const stoppable =
    program?.type === "installing" && program.install.cancellable
  const { version, others } = getAgentChecks(
    agent,
    checks,
    latest,
    ownCliCopy(readiness),
    isInstallUnused(readiness)
  )
  const shown = others.filter(({ check_id: id, status }) => {
    if (PROGRAM_CHECKS.includes(id)) return false
    if (!there && INSTALLED_CHECKS.includes(id)) return false
    return status !== "pass"
  })
  return (
    <>
      <SettingGroup
        description={agent.description}
        control={
          <div className="flex items-center gap-1.5">
            <Action
              icon={RefreshCw}
              loading={looking && (asked || !checks)}
              onClick={() => {
                setAsked(true)
                onRecheck()
              }}
            >
              {t("menu.recheck")}
            </Action>
            <Action icon={Stethoscope} onClick={onDiagnose}>
              {t("actions.diagnose")}
            </Action>
          </div>
        }
      >
        <SettingCard>
          {/* Also of one that isn't installed: new conversations offer it as
              long as it is on. */}
          <Item
            icon={Power}
            title={t("list.enabled")}
            control={
              <Switch
                checked={row.enabled}
                disabled={isFirstInstall(row)}
                onCheckedChange={onEnable}
                aria-label={t("list.enable", { name: agent.name })}
              />
            }
          >
            <Line>{t("list.enabledHint")}</Line>
          </Item>
          <Program
            row={row}
            check={version}
            fixing={fixing}
            fixError={fixError}
            doing={doing}
            onAct={onAct}
            onFix={onFix}
            onCheckFix={onCheckFix}
          />
          {shown.map((check) => (
            <Check
              key={check.check_id}
              check={check}
              doing={doing}
              onFix={onCheckFix}
            />
          ))}
        </SettingCard>
        {checks?.error ? <SettingsError>{checks.error}</SettingsError> : null}
      </SettingGroup>
      {log.length > 0 || now ? (
        <SettingGroup
          title={t("list.installLog")}
          control={
            stoppable ? (
              <Action icon={X} onClick={() => onAct("cancel_install")}>
                {t("list.action.cancel_install")}
              </Action>
            ) : null
          }
        >
          <InstallLog lines={log} now={now} />
        </SettingGroup>
      ) : null}
    </>
  )
}

/** One row: an icon and what it is about, what can be done about it at the
 *  end of that line, and the rest under them. */
function Item({
  icon: Icon,
  tone = "text-muted-foreground",
  title,
  control,
  below,
  children,
}: {
  icon: LucideIcon
  tone?: string
  title: ReactNode
  control?: ReactNode
  /** Over the whole width, under the text and the control. */
  below?: ReactNode
  children?: ReactNode
}) {
  return (
    <div className="flex items-start gap-2.5 p-3">
      <span className="flex h-6 shrink-0 items-center">
        <Icon aria-hidden className={cn("size-4", tone)} />
      </span>
      <div className="min-w-0 flex-1">
        <div className="flex items-start justify-between gap-3">
          <div className="min-w-0">
            <p className="text-sm leading-6 font-medium break-words tabular-nums">
              {title}
            </p>
            {children}
          </div>
          {control ? (
            <div className="flex min-h-6 shrink-0 items-center">{control}</div>
          ) : null}
        </div>
        {below}
      </div>
    </div>
  )
}

function Line({ className, ...props }: ComponentProps<"p">) {
  return (
    <p
      className={cn(
        "text-xs leading-5 [overflow-wrap:anywhere] text-muted-foreground",
        className
      )}
      {...props}
    />
  )
}

function Buttons({ children }: { children: ReactNode }) {
  return (
    <div className="mt-2 flex flex-wrap gap-1.5 empty:hidden">{children}</div>
  )
}

/** A button that turns while what it began is under way. */
function Action({
  icon: Icon,
  loading = false,
  disabled,
  children,
  ...props
}: ComponentProps<typeof Button> & { icon?: LucideIcon; loading?: boolean }) {
  return (
    <Button
      type="button"
      size="xs"
      variant="outline"
      disabled={disabled || loading}
      aria-busy={loading || undefined}
      {...props}
    >
      {loading ? (
        <Loader2 className="animate-spin" aria-hidden />
      ) : Icon ? (
        <Icon aria-hidden />
      ) : null}
      {children}
    </Button>
  )
}

/** What can be done with the program first of all. */
interface Offer {
  label: string
  icon?: LucideIcon
  onClick: () => void
  disabled?: boolean
  /** The fix of its readiness it is, if it is one. */
  fix?: ReadinessFix
  /** It is what there is to do, not just something that can be done. */
  primary?: boolean
}

/** What gets a program that starts, in place of one that isn't there or
 *  doesn't: Codeg's own copy, another one, or the folder it shares. */
const REPLACING_FIXES: readonly ReadinessFix[] = [
  "use_managed",
  "choose_binary",
  "repair_shared_folder",
]
/** What the first button does already, however it goes about it. */
const FIRST_FIXES: readonly UiFixAction["kind"][] = [
  "download_binary",
  "install_npx",
  "upgrade_binary",
  "upgrade_npx",
  "upgrade_system",
  "open_url",
]
const UNINSTALLS: readonly UiFixAction["kind"][] = [
  "uninstall_binary",
  "uninstall_npx",
]

const ACTION_ICON: Partial<Record<AgentRowAction, LucideIcon>> = {
  install: Download,
  install_guide: BookOpen,
  update: ArrowUp,
  retry: RotateCcw,
}
const READINESS_ICON: Partial<Record<ReadinessFix, LucideIcon>> = {
  install: Download,
  use_managed: PackageCheck,
  choose_binary: FolderOpen,
  use_automatic: Undo2,
  repair_shared_folder: Wrench,
}

/** What it is installed with isn't there yet. */
const isHeldBack = (fix: UiFixAction): boolean =>
  "disabled" in fix && fix.disabled === true

/** The program: its version, where it is from, what is wrong with it, and
 *  everything that can be done to it. */
function Program({
  row,
  check,
  fixing,
  fixError,
  doing,
  onAct,
  onFix,
  onCheckFix,
}: {
  row: AgentRow
  check: VersionCheck | null
} & Pick<
  AgentVersionPanelProps,
  "fixing" | "fixError" | "doing" | "onAct" | "onFix" | "onCheckFix"
>) {
  const t = useTranslations("AcpAgentSettings")
  const tReadiness = useTranslations("AgentReadiness")
  const format = useFormatter()
  const textOf = useProgramText()
  const { agent, newer, readiness, settled: program } = row

  const missing = program?.type === "not_installed"
  const wrong = program?.type === "too_old" || program?.type === "broken"
  const version = missing ? null : row.version
  // What is being done to it isn't what is wrong with it.
  const problem =
    wrong && readiness
      ? readinessStatusText(
          tReadiness,
          format,
          readiness.install.type === "installing"
            ? { ...readiness, install: { type: "idle" } }
            : readiness
        )
      : null
  const title = version
    ? t("version.current", { version })
    : (problem ?? (program ? textOf(program, newer) : t("version.undetected")))

  const offer = (): Offer | null => {
    const fix = readiness?.fix
    const broken = program?.type === "broken" && program.why === "broken"
    if (
      fix &&
      // One of Codeg's own that doesn't start is installed in another version.
      (REPLACING_FIXES.includes(fix) || (broken && fix === "install")) &&
      (missing || broken || program?.type === "too_old")
    ) {
      const label = readinessFixLabel(tReadiness, fix, readiness)
      return label
        ? {
            label,
            icon: READINESS_ICON[fix],
            fix,
            onClick: () => onFix(fix),
            primary: true,
          }
        : null
    }
    // Trying again is looking again then, and that has a button of its own.
    const action = broken ? null : programAction({ agent, program, newer })
    if (action) {
      // There is none for this computer.
      if (missing && check?.fixes.length === 0) return null
      const runtime =
        program?.type === "broken" && program.why === "needs_runtime"
          ? program.runtime
          : null
      return {
        label:
          action === "update" && newer
            ? t("list.upgradeTo", { version: newer })
            : runtime
              ? tReadiness("fix.installRuntime", { runtime })
              : t(`list.action.${action}`),
        icon: ACTION_ICON[action],
        onClick: () => onAct(action),
        disabled: missing && check?.fixes.some(isHeldBack),
        fix: action === "retry" || runtime ? fix : undefined,
        primary: true,
      }
    }
    const first = check?.fixes.find(({ kind }) => !UNINSTALLS.includes(kind))
    return first
      ? {
          label: first.label,
          icon: FIX_ICON[first.kind],
          onClick: () => onCheckFix(first),
          disabled: isHeldBack(first),
          primary: wrong,
        }
      : null
  }
  const main = offer()

  const fixes = [
    ...(check?.fixes ?? []).filter(
      ({ kind }) => !main || !FIRST_FIXES.includes(kind)
    ),
    ...(check?.footerFixes ?? []),
  ]
  const removal = fixes.find(({ kind }) => UNINSTALLS.includes(kind))
  const copies = copyChoices(row).filter((fix) => fix !== main?.fix)

  // The one button that what is under way belongs to.
  const turning = (): "main" | RunningActionKind | ReadinessFix | null => {
    // uv has a row of its own.
    const own =
      doing === "install_uv" || fixes.some(({ kind }) => kind === doing)
    if (doing) return own ? doing : "main"
    if (fixing) return fixing === main?.fix ? "main" : fixing
    if (!row.queued && row.program?.type !== "installing") return null
    // What is installed beside a copy of the user's is Codeg's.
    return copies.includes("use_managed") ? "use_managed" : "main"
  }
  const turns = turning()

  // An upgrade that failed is worth a word until there is nothing newer.
  const failedLog =
    readiness?.install.type === "failed" &&
    (newer || (program?.type === "broken" && program.why === "install_failed"))
      ? readiness.install.log
      : null
  const updateCommand =
    program?.type === "too_old" ? readiness?.update_command : null

  const failure = failureReason(failedLog)
  const from =
    readiness && !missing ? readinessSourceText(tReadiness, readiness) : null
  const { registry_version: recommended, distribution_type: kind } = agent
  const about = check
    ? [
        recommended &&
        recommended !== version &&
        !newer &&
        kind !== "system" &&
        agent.custom_source !== "manual"
          ? t("version.recommended", { version: recommended })
          : null,
        // The button says so.
        newer && check.status === "warn" ? null : check.message,
      ]
        .filter(Boolean)
        .join(" · ")
    : null
  const advisories = (readiness?.advisories ?? []).flatMap((advisory) =>
    advisory.type === "update_available"
      ? []
      : (readinessAdvisoryText(tReadiness, format, advisory) ?? [])
  )

  const look =
    program?.type === "broken"
      ? CHECK_ICON.fail
      : program?.type === "too_old" || (check?.status === "fail" && !missing)
        ? CHECK_ICON.warn
        : { icon: Package }
  return (
    <Item
      {...look}
      title={
        <span aria-live="polite" aria-atomic="true">
          {title}
        </span>
      }
      control={
        main ? (
          <Action
            icon={main.icon}
            loading={turns === "main"}
            variant={main.primary ? "default" : "outline"}
            disabled={main.disabled}
            onClick={main.onClick}
          >
            {main.label}
          </Action>
        ) : null
      }
      below={
        <Buttons>
          {copies.map((fix) => (
            <Action
              key={fix}
              icon={READINESS_ICON[fix]}
              loading={turns === fix}
              onClick={() => onFix(fix)}
            >
              {readinessFixLabel(tReadiness, fix, readiness)}
            </Action>
          ))}
          {fixes.map((fix, index) =>
            fix === removal ? null : (
              <FixButton
                key={`${fix.kind}-${index}`}
                fix={fix}
                loading={turns === fix.kind}
                onClick={() => onCheckFix(fix)}
              />
            )
          )}
          {updateCommand ? (
            <CopyButton
              size="xs"
              text={updateCommand}
              label={tReadiness("copyCommand")}
              copiedLabel={tReadiness("copied")}
            />
          ) : null}
          {failedLog ? (
            <CopyButton
              size="xs"
              text={failedLog}
              label={tReadiness("copyLog")}
              copiedLabel={tReadiness("copied")}
            />
          ) : null}
          {removal ? (
            <FixButton
              fix={removal}
              loading={turns === removal.kind}
              onClick={() => onCheckFix(removal)}
            />
          ) : null}
        </Buttons>
      }
    >
      {problem && version ? (
        <Line className="text-foreground">{problem}</Line>
      ) : null}
      {failure ? (
        <Line className="line-clamp-3 text-destructive">{failure}</Line>
      ) : null}
      {fixError ? (
        <Line role="alert" className="text-destructive">
          {fixError}
        </Line>
      ) : null}
      {from ? <Line>{from}</Line> : null}
      {about ? <Line>{about}</Line> : null}
      {advisories.map((advisory) => (
        <Line key={advisory}>{advisory}</Line>
      ))}
    </Item>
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
  check,
  doing,
  onFix,
}: {
  check: UiCheckItem
  doing: RunningActionKind | null
  onFix: (fix: UiFixAction) => void
}) {
  return (
    <Item
      {...CHECK_ICON[check.status]}
      title={check.label}
      below={
        <Buttons>
          {check.fixes.map((fix, index) => (
            <FixButton
              key={`${fix.kind}-${index}`}
              fix={fix}
              loading={fix.kind === doing}
              onClick={() => onFix(fix)}
            />
          ))}
        </Buttons>
      }
    >
      <Line>{check.message}</Line>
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
  loading,
  onClick,
}: {
  fix: UiFixAction
  loading: boolean
  onClick: () => void
}) {
  const removes = UNINSTALLS.includes(fix.kind)
  return (
    <Action
      icon={FIX_ICON[fix.kind]}
      loading={loading}
      variant={removes ? "destructive" : "outline"}
      disabled={isHeldBack(fix)}
      onClick={onClick}
      className={cn(
        // A version can be long: it wraps rather than leaving the row.
        "h-auto min-h-6 max-w-full shrink py-0.5 text-start [overflow-wrap:anywhere] whitespace-normal",
        // Away from what is pressed more often.
        removes && "ms-auto",
        // Nobody has vetted that release: it wears the warning's colours.
        fix.kind === "upgrade_latest" &&
          "border-amber-500/40 bg-amber-500/10 text-amber-700 hover:bg-amber-500/20 hover:text-amber-800 dark:text-amber-300 dark:hover:text-amber-200"
      )}
    >
      {fix.label}
    </Action>
  )
}

function InstallLog({
  lines,
  now,
}: {
  lines: readonly string[]
  /** How far it is, while it goes on. */
  now: string | null
}) {
  const t = useTranslations("AcpAgentSettings.list")
  const box = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const element = box.current
    if (element) element.scrollTop = element.scrollHeight
  }, [lines, now])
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
      {/* A number that counts up isn't read out each time. */}
      {now ? <div aria-live="off">{now}</div> : null}
    </div>
  )
}
