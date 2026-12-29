"use client"

import { useCallback, useEffect, useId, useRef, useState } from "react"
import { useFormatter, useLocale, useTranslations } from "next-intl"
import { CheckCircle2, Loader2, XCircle } from "lucide-react"

import { AgentIcon } from "@/components/agent-icon"
import {
  installProgressText,
  instanceKind,
} from "@/components/agents/readiness-row"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Progress } from "@/components/ui/progress"
import {
  parseReadinessSnapshot,
  type AgentInstanceId,
  type ReadinessSnapshot,
} from "@/lib/agent-contract"
import {
  applyReadinessFix,
  cancelAgentInstall,
  getAgentInstallPlan,
  listAgentReadiness,
  subscribeAgentReadiness,
  type InstallPlan,
  type InstallPrerequisite,
} from "@/lib/api/agent-readiness"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { formatBytes } from "@/lib/harness/display"
import { onTransportReconnect } from "@/lib/platform"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"

import { CopyButton } from "./copy-button"
import { directFixLabel, routeLabel, type InstallT } from "./install-labels"
import {
  acceptInstallSnapshot,
  directFix,
  failureReason,
  installView,
  type InstallView,
  type SnapshotSource,
} from "./install-model"

export interface AgentInstallDialogProps {
  instance: AgentInstanceId
  open: boolean
  onOpenChange(open: boolean): void
  /**
   * "Choose an installed binary…" after a failed install. Without it the
   * failure doesn't offer one.
   */
  onChooseBinary?: () => void
  /** What this dialog's own requests return, for a list kept elsewhere. */
  onSnapshot?: (snapshot: ReadinessSnapshot) => void
}

/**
 * Installs Codeg's copy of an agent, explaining it first (DESIGN §8.4): how
 * and from where, the version, the folder, the size and what it needs, with
 * the equivalent command to copy. A missing prerequisite blocks Install until
 * it's there. Progress and failure come from the readiness snapshot. Closing
 * the dialog doesn't stop the install, "Cancel install" does: its progress
 * stays on the agent's row.
 *
 * The same component serves `/mobile`.
 */
export function AgentInstallDialog({
  instance,
  open,
  onOpenChange,
  onChooseBinary,
  onSnapshot,
}: AgentInstallDialogProps) {
  const t = useTranslations("AgentInstall")
  const kind = instanceKind(instance)
  const agent = getAgentLabel(kind)
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-lg">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <span aria-hidden className="flex shrink-0">
              <AgentIcon agentType={kind} className="size-5" />
            </span>
            <span className="min-w-0 truncate">
              {t("install.title", { agent })}
            </span>
          </DialogTitle>
          <DialogDescription>
            {t("install.description", { agent })}
          </DialogDescription>
        </DialogHeader>
        {/* Mounted only while the dialog is open: each opening reads the
            plan afresh. */}
        <InstallBody
          key={instance}
          instance={instance}
          agent={agent}
          onClose={() => onOpenChange(false)}
          onChooseBinary={onChooseBinary}
          onSnapshot={onSnapshot}
        />
      </DialogContent>
    </Dialog>
  )
}

/** What the CLIs Codeg downloads from their makers are installed with by hand,
 *  for where those can't be reached: Codeg finds them then. */
const NPM_COMMANDS: Partial<Record<AgentType, string>> = {
  claude_code: "npm install -g @anthropic-ai/claude-code",
  codex: "npm install -g @openai/codex",
  pi: "npm install -g @earendil-works/pi-coding-agent",
}

interface PlanResult {
  /** The load this answers; a newer one is on its way while they differ. */
  load: number
  plan?: InstallPlan
  error?: string
}

interface InstallBodyProps {
  instance: AgentInstanceId
  agent: string
  onClose(): void
  onChooseBinary?: () => void
  onSnapshot?: (snapshot: ReadinessSnapshot) => void
}

function InstallBody({
  instance,
  agent,
  onClose,
  onChooseBinary,
  onSnapshot,
}: InstallBodyProps) {
  const t = useTranslations("AgentInstall")
  const tr = useTranslations("AgentReadiness")

  const [load, setLoad] = useState(0)
  const [planResult, setPlanResult] = useState<PlanResult | null>(null)
  const [fixing, setFixing] = useState<string | null>(null)
  const [fixError, setFixError] = useState<string | null>(null)

  const [started, setStarted] = useState(false)
  const [pending, setPending] = useState(false)
  const [snapshot, setSnapshot] = useState<ReadinessSnapshot | null>(null)
  const [requestError, setRequestError] = useState<string | null>(null)
  const [cancelError, setCancelError] = useState<string | null>(null)

  // The install's last accepted snapshot, and whether Install was pressed
  // here: the readiness event reads both between renders.
  const latest = useRef<ReadinessSnapshot | null>(null)
  const startedRef = useRef(false)
  // Bumped per Install: an older attempt's answer is dropped.
  const attempt = useRef(0)
  const onSnapshotRef = useRef(onSnapshot)
  useEffect(() => {
    onSnapshotRef.current = onSnapshot
  }, [onSnapshot])

  useEffect(() => {
    let cancelled = false
    getAgentInstallPlan(instance).then(
      (plan) => {
        if (!cancelled) setPlanResult({ load, plan })
      },
      (err: unknown) => {
        if (!cancelled) setPlanResult({ load, error: toErrorMessage(err) })
      }
    )
    return () => {
      cancelled = true
    }
  }, [instance, load])

  const receive = useCallback(
    (next: ReadinessSnapshot, source: SnapshotSource): boolean => {
      if (!acceptInstallSnapshot(latest.current, next, source)) return false
      latest.current = next
      setSnapshot(next)
      return true
    },
    []
  )

  useEffect(() => {
    const unsubscribe = subscribeAgentReadiness((value) => {
      const next = parseReadinessSnapshot(value)
      if (!next || next.instance !== instance || !startedRef.current) return
      receive(next, "event")
    })
    // How the install went on while the connection was gone was missed.
    const offReconnect = onTransportReconnect(() => {
      const token = attempt.current
      const known = latest.current
      if (!known) return
      listAgentReadiness().then(
        (list) => {
          if (token !== attempt.current) return
          const next = list
            .map(parseReadinessSnapshot)
            .find((one) => one?.instance === instance)
          // An event since then is newer than the list.
          const newest = latest.current === known
          if (next) receive(next, newest ? "event" : "response")
        },
        () => {}
      )
    })
    return () => {
      offReconnect?.()
      unsubscribe()
    }
  }, [instance, receive])

  const install = () => {
    const token = ++attempt.current
    latest.current = null
    startedRef.current = true
    setStarted(true)
    setPending(true)
    setSnapshot(null)
    setRequestError(null)
    setCancelError(null)
    applyReadinessFix(instance, "install").then(
      (value) => {
        if (token !== attempt.current) return
        setPending(false)
        const next = parseReadinessSnapshot(value)
        if (next && receive(next, "response")) onSnapshotRef.current?.(next)
      },
      (err: unknown) => {
        if (token !== attempt.current) return
        setPending(false)
        setRequestError(toErrorMessage(err))
      }
    )
  }

  // The events say how it ends; the answer may be older than the last one.
  const cancel = () => {
    setCancelError(null)
    cancelAgentInstall(instance).catch((err: unknown) => {
      setCancelError(toErrorMessage(err))
    })
  }

  const fixPrerequisite = (prerequisite: InstallPrerequisite) => {
    const fix = directFix(prerequisite.fix)
    if (!fix) return
    setFixing(prerequisite.name)
    setFixError(null)
    applyReadinessFix(instance, fix).then(
      (value) => {
        const next = parseReadinessSnapshot(value)
        if (next) onSnapshotRef.current?.(next)
        setFixing(null)
        setLoad((n) => n + 1)
      },
      (err: unknown) => {
        setFixing(null)
        setFixError(toErrorMessage(err))
      }
    )
  }

  const view = installView({ started, pending, snapshot, error: requestError })
  const planLoading = planResult?.load !== load
  const plan = planResult?.plan ?? null
  const blocked = plan?.prerequisites.some((p) => !p.met) ?? false
  const byHand = plan?.command ?? NPM_COMMANDS[instanceKind(instance)] ?? null
  const canInstall = !planLoading && !!plan && !blocked && fixing === null

  return (
    <>
      <div aria-live="polite" className="grid min-w-0 gap-4">
        {view.phase === "plan" ? (
          <PlanDetails
            t={t}
            loading={planLoading}
            plan={plan}
            error={planResult?.error ?? null}
            byHand={byHand}
            fixing={fixing}
            fixError={fixError}
            onReload={() => setLoad((n) => n + 1)}
            onFix={fixPrerequisite}
            onChooseBinary={onChooseBinary}
          />
        ) : (
          <InstallStatus
            t={t}
            agent={agent}
            view={view}
            cancelError={cancelError}
            byHand={byHand}
            onChooseBinary={onChooseBinary}
          />
        )}
      </div>
      <DialogFooter>
        {view.phase === "plan" && (
          <>
            <Button variant="outline" onClick={onClose}>
              {t("install.cancel")}
            </Button>
            <Button disabled={!canInstall} onClick={install}>
              {t("install.start")}
            </Button>
          </>
        )}
        {view.phase === "installing" && (
          <>
            {view.install?.cancellable && (
              <Button variant="ghost" onClick={cancel}>
                {tr("cancelInstall")}
              </Button>
            )}
            <Button variant="outline" onClick={onClose}>
              {t("install.close")}
            </Button>
          </>
        )}
        {view.phase === "succeeded" && (
          <Button onClick={onClose}>{t("install.done")}</Button>
        )}
        {view.phase === "failed" && (
          <>
            <Button variant="outline" onClick={onClose}>
              {t("install.close")}
            </Button>
            <Button onClick={install}>{t("install.retry")}</Button>
          </>
        )}
      </DialogFooter>
    </>
  )
}

const MONO_VALUE = "font-mono text-xs leading-5 break-all"

interface DetailRow {
  label: string
  value: string
  mono?: boolean
}

interface PlanDetailsProps {
  t: InstallT
  loading: boolean
  plan: InstallPlan | null
  error: string | null
  /** The command that installs it without Codeg. */
  byHand: string | null
  fixing: string | null
  fixError: string | null
  onReload(): void
  onFix(prerequisite: InstallPrerequisite): void
  onChooseBinary?: () => void
}

function PlanDetails({
  t,
  loading,
  plan,
  error,
  byHand,
  fixing,
  fixError,
  onReload,
  onFix,
  onChooseBinary,
}: PlanDetailsProps) {
  const locale = useLocale()
  const prerequisitesId = useId()

  if (!plan) {
    if (loading) return <ProgressLine label={t("install.loading")} />
    return (
      <div className="grid min-w-0 gap-3">
        <p role="alert" className="text-sm break-words text-destructive">
          {t("install.loadFailed", { message: error ?? "" })}
        </p>
        {byHand && <CommandLine t={t} command={byHand} />}
        <div className="flex flex-wrap gap-2">
          <Button variant="outline" size="sm" onClick={onReload}>
            {t("install.reload")}
          </Button>
          {onChooseBinary && (
            <Button variant="outline" size="sm" onClick={onChooseBinary}>
              {t("install.chooseBinary")}
            </Button>
          )}
        </div>
      </div>
    )
  }

  const rows: DetailRow[] = [
    { label: t("install.route"), value: routeLabel(t, plan.route) },
    { label: t("install.version"), value: plan.version, mono: true },
    { label: t("install.source"), value: plan.source, mono: true },
    { label: t("install.directory"), value: plan.directory, mono: true },
  ]
  if (typeof plan.sizeBytes === "number" && plan.sizeBytes > 0) {
    rows.push({
      label: t("install.size"),
      value: formatBytes(plan.sizeBytes, locale),
    })
  }
  const blocked = plan.prerequisites.some((p) => !p.met)
  const busy = fixing !== null || loading

  return (
    <div className="grid min-w-0 gap-4">
      <dl aria-label={t("install.detailsLabel")} className="grid gap-2 text-sm">
        {rows.map((row) => (
          <div
            key={row.label}
            className="grid gap-x-4 gap-y-0.5 sm:grid-cols-[7rem_minmax(0,1fr)]"
          >
            <dt className="text-muted-foreground">{row.label}</dt>
            <dd className={cn("min-w-0", row.mono && MONO_VALUE)}>
              {row.value}
            </dd>
          </div>
        ))}
      </dl>

      {plan.prerequisites.length > 0 && (
        <section aria-labelledby={prerequisitesId} className="grid gap-2">
          <h3 id={prerequisitesId} className="text-sm font-medium">
            {t("install.prerequisites")}
          </h3>
          <ul className="grid gap-1.5">
            {plan.prerequisites.map((prerequisite) => (
              <Prerequisite
                key={prerequisite.name}
                t={t}
                prerequisite={prerequisite}
                fixing={fixing === prerequisite.name}
                disabled={busy}
                onFix={() => onFix(prerequisite)}
              />
            ))}
          </ul>
          {blocked && (
            <div className="flex flex-wrap items-center gap-2">
              <p className="text-xs text-muted-foreground">
                {t("install.blocked")}
              </p>
              <Button
                variant="ghost"
                size="sm"
                disabled={busy}
                onClick={onReload}
              >
                {loading && <Loader2 className="animate-spin" aria-hidden />}
                {t("install.checkAgain")}
              </Button>
            </div>
          )}
          {fixError && (
            <p role="alert" className="text-sm break-words text-destructive">
              {t("install.fixFailed", { message: fixError })}
            </p>
          )}
        </section>
      )}

      {plan.command && <CommandLine t={t} command={plan.command} />}
    </div>
  )
}

/** "Or run it yourself:", and what. */
function CommandLine({ t, command }: { t: InstallT; command: string }) {
  return (
    <div className="grid min-w-0 gap-1.5">
      <p className="text-xs text-muted-foreground">{t("install.command")}</p>
      <div className="flex min-w-0 flex-wrap items-start gap-2 rounded-lg border bg-muted/40 px-3 py-2">
        <code className="min-w-0 flex-1 font-mono text-xs leading-5 break-all select-all">
          {command}
        </code>
        <CopyButton
          text={command}
          label={t("copyCommand")}
          copiedLabel={t("copied")}
          variant="ghost"
        />
      </div>
    </div>
  )
}

interface PrerequisiteProps {
  t: InstallT
  prerequisite: InstallPrerequisite
  fixing: boolean
  disabled: boolean
  onFix(): void
}

function Prerequisite({
  t,
  prerequisite,
  fixing,
  disabled,
  onFix,
}: PrerequisiteProps) {
  const tr = useTranslations("AgentReadiness")
  const { name, met } = prerequisite
  const fix = met ? null : directFix(prerequisite.fix)
  const Icon = met ? CheckCircle2 : XCircle
  return (
    <li
      data-met={met}
      className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-sm"
    >
      <Icon
        className={cn(
          "size-4 shrink-0",
          met ? "text-emerald-500" : "text-destructive"
        )}
        aria-hidden
      />
      <span className="min-w-0 break-words">
        {met
          ? t("install.prerequisiteMet", { name })
          : t("install.prerequisiteMissing", { name })}
      </span>
      {fix && (
        <Button variant="outline" size="xs" disabled={disabled} onClick={onFix}>
          {fixing && <Loader2 className="animate-spin" aria-hidden />}
          {directFixLabel(tr, fix)}
        </Button>
      )}
      {!met && !fix && (
        <span className="text-xs text-muted-foreground">
          {t("install.installYourself", { name })}
        </span>
      )}
    </li>
  )
}

interface InstallStatusProps {
  t: InstallT
  agent: string
  view: Exclude<InstallView, { phase: "plan" }>
  cancelError: string | null
  /** The command that installs it without Codeg. */
  byHand: string | null
  onChooseBinary?: () => void
}

function InstallStatus({
  t,
  agent,
  view,
  cancelError,
  byHand,
  onChooseBinary,
}: InstallStatusProps) {
  const tr = useTranslations("AgentReadiness")
  const format = useFormatter()
  switch (view.phase) {
    case "installing": {
      const label = view.install
        ? installProgressText(tr, format, view.install)
        : tr("status.installing")
      const progress = view.install?.progress
      return (
        <div className="grid gap-2">
          <ProgressLine label={label} />
          {progress !== undefined && (
            <Progress value={progress} className="h-1.5" aria-label={label} />
          )}
          {cancelError && (
            <p role="alert" className="text-xs break-words text-destructive">
              {cancelError}
            </p>
          )}
          <p className="text-xs text-muted-foreground">
            {t("install.continuesInBackground")}
          </p>
        </div>
      )
    }
    case "succeeded":
      return (
        <div role="status" className="flex items-start gap-3">
          <CheckCircle2
            className="mt-0.5 size-5 shrink-0 text-emerald-500"
            aria-hidden
          />
          <p className="min-w-0 font-medium">
            {t("install.succeeded", { agent })}
          </p>
        </div>
      )
    case "failed": {
      // A log of blank lines is no log: it has no reason in it and nothing
      // worth copying. With neither a reason nor a log, the title says it
      // all — there is no log to point at.
      const lastLine = failureReason(view.log)
      const log = lastLine === null ? null : view.log
      const reason = view.error
        ? t("install.requestFailed", { message: view.error })
        : lastLine
      return (
        <div className="grid gap-3">
          <div role="alert" className="flex items-start gap-3">
            <XCircle
              className="mt-0.5 size-5 shrink-0 text-destructive"
              aria-hidden
            />
            <div className="grid min-w-0 gap-1">
              <p className="font-medium">{t("install.failed")}</p>
              {reason && (
                <p className="text-sm break-words text-muted-foreground">
                  {reason}
                </p>
              )}
            </div>
          </div>
          {byHand && <CommandLine t={t} command={byHand} />}
          {(log || onChooseBinary) && (
            <div className="flex flex-wrap gap-2">
              {log && (
                <CopyButton
                  text={log}
                  label={t("copyLog")}
                  copiedLabel={t("copied")}
                />
              )}
              {onChooseBinary && (
                <Button variant="outline" size="sm" onClick={onChooseBinary}>
                  {t("install.chooseBinary")}
                </Button>
              )}
            </div>
          )}
        </div>
      )
    }
  }
}

function ProgressLine({ label }: { label: string }) {
  return (
    <p
      role="status"
      className="flex items-center gap-2 text-sm text-muted-foreground"
    >
      <Loader2 className="size-4 shrink-0 animate-spin" aria-hidden />
      {label}
    </p>
  )
}
