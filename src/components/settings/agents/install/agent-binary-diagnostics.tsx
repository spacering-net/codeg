"use client"

import { useEffect, useId, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { Loader2, SquareTerminal } from "lucide-react"

import { instanceKind } from "@/components/agents/readiness-row"
import { TerminalView } from "@/components/terminal/terminal-view"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import { useIsMobile } from "@/hooks/use-mobile"
import type { AgentInstanceId } from "@/lib/agent-contract"
import {
  getAgentDiagnostics,
  refreshAgentReadiness,
  runAgentUpdateInTerminal,
  type AgentDiagnostics,
  type CliCandidate,
} from "@/lib/api/agent-readiness"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { cn } from "@/lib/utils"

import { CopyButton } from "./copy-button"
import { originLabel, verdictLabel, type InstallT } from "./install-labels"

export interface AgentBinaryDiagnosticsProps {
  instance: AgentInstanceId
  /** Bumped to look again ("Run again" in the diagnostics dialog). */
  reloadToken?: number
}

interface DiagnosticsResult {
  /** The load this answers; a newer one is on its way while they differ. */
  key: string
  /** The last list read, kept while a newer one loads. */
  value?: AgentDiagnostics
  error?: string
}

/**
 * The agent half of the diagnostics dialog (DESIGN §8.4): every candidate
 * binary Codeg found, in the order it looks, with why it was used or skipped;
 * the command that updates the user's own copy, which Codeg never updates
 * itself, with "Run in terminal"; and the last install's log.
 */
export function AgentBinaryDiagnostics({
  instance,
  reloadToken = 0,
}: AgentBinaryDiagnosticsProps) {
  const t = useTranslations("AgentInstall")
  const agent = getAgentLabel(instanceKind(instance))
  const headingId = useId()
  // Bumped after an update finishes in the terminal.
  const [rechecks, setRechecks] = useState(0)
  const [result, setResult] = useState<DiagnosticsResult | null>(null)
  const key = `${instance}:${reloadToken}:${rechecks}`

  useEffect(() => {
    let cancelled = false
    getAgentDiagnostics(instance).then(
      (value) => {
        if (!cancelled) setResult({ key, value })
      },
      (err: unknown) => {
        if (cancelled) return
        const error = toErrorMessage(err)
        setResult((prev) => ({ key, value: prev?.value, error }))
      }
    )
    return () => {
      cancelled = true
    }
  }, [instance, key])

  const loading = result?.key !== key
  const value = result?.value
  const error = loading ? undefined : result?.error

  return (
    <section
      aria-labelledby={headingId}
      className="overflow-hidden rounded-lg border bg-card/40"
    >
      <div className="border-b bg-muted/30 px-3 py-1.5">
        <h4 id={headingId} className="text-xs font-semibold tracking-wide">
          {t("diagnostics.title", { agent })}
        </h4>
      </div>
      <div className="grid gap-3 px-3 py-2.5">
        <p className="text-2xs text-muted-foreground">
          {t("diagnostics.description")}
        </p>
        {loading && (
          <p
            role="status"
            className="flex items-center gap-2 text-xs text-muted-foreground"
          >
            <Loader2 className="size-3.5 animate-spin" aria-hidden />
            {t("diagnostics.loading")}
          </p>
        )}
        {error && (
          <p role="alert" className="text-xs break-words text-destructive">
            {t("diagnostics.loadFailed", { message: error })}
          </p>
        )}
        {value && <Candidates t={t} agent={agent} list={value.candidates} />}
        {value?.updateCommand && (
          <UpdateMine
            t={t}
            instance={instance}
            agent={agent}
            command={value.updateCommand}
            onUpdated={() => setRechecks((n) => n + 1)}
          />
        )}
        {value?.lastInstallLog && (
          <InstallLog t={t} log={value.lastInstallLog} />
        )}
      </div>
    </section>
  )
}

interface CandidatesProps {
  t: InstallT
  agent: string
  list: CliCandidate[]
}

function Candidates({ t, agent, list }: CandidatesProps) {
  if (list.length === 0) {
    return (
      <p className="text-xs text-muted-foreground">
        {t("diagnostics.empty", { agent })}
      </p>
    )
  }
  return (
    <ol
      aria-label={t("diagnostics.listLabel")}
      className="divide-y divide-border/40 rounded-md border"
    >
      {list.map((candidate, index) => {
        const used = candidate.verdict === "used"
        return (
          <li
            key={`${index}:${candidate.path}`}
            data-verdict={candidate.verdict}
            aria-current={used ? "true" : undefined}
            className={cn("grid gap-1 px-2.5 py-2", used && "bg-emerald-500/5")}
          >
            <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
              <code className="min-w-0 font-mono text-2xs break-all">
                {candidate.path}
              </code>
              {used && (
                <Badge variant="secondary">
                  {verdictLabel(t, candidate.verdict)}
                </Badge>
              )}
            </div>
            <div className="flex flex-wrap gap-x-3 gap-y-0.5 text-2xs text-muted-foreground">
              <span className="font-mono">
                {candidate.version || t("diagnostics.noVersion")}
              </span>
              <span>{originLabel(t, candidate.origin)}</span>
              {!used && <span>{verdictLabel(t, candidate.verdict)}</span>}
            </div>
            {candidate.detail && (
              <p className="text-2xs break-words text-muted-foreground/80">
                {candidate.detail}
              </p>
            )}
          </li>
        )
      })}
    </ol>
  )
}

type UpdateRun =
  | { state: "idle" }
  | { state: "starting" }
  | { state: "running"; terminalId: string; attempt: number }
  | { state: "error"; message: string }

interface UpdateMineProps {
  t: InstallT
  instance: AgentInstanceId
  agent: string
  command: string
  /** The update finished and readiness looked again. */
  onUpdated(): void
}

/**
 * "Update mine": Codeg never touches the user's own install, so it shows the
 * command that updates it the way it was installed, to copy or to run in a
 * Codeg terminal. The backend starts that terminal with the command it
 * computed; when it exits, readiness looks at the agent again.
 */
function UpdateMine({
  t,
  instance,
  agent,
  command,
  onUpdated,
}: UpdateMineProps) {
  const [run, setRun] = useState<UpdateRun>({ state: "idle" })
  const [rechecking, setRechecking] = useState(false)
  // The last run whose terminal exited.
  const [exited, setExited] = useState(0)
  // Which run's exit was already handled: the view can report it twice.
  const handledExit = useRef(0)
  const attempts = useRef(0)
  // A touch screen types with an on-screen keyboard that has no Esc, Tab or
  // arrows: the terminal's key bar supplies them, as in the terminal panel.
  const mobileUi = useMobileUi()
  const touch = useIsMobile() || mobileUi

  const start = () => {
    const attempt = ++attempts.current
    setRun({ state: "starting" })
    runAgentUpdateInTerminal(instance).then(
      ({ terminalId }) => {
        if (attempt !== attempts.current) return
        setRun({ state: "running", terminalId, attempt })
      },
      (err: unknown) => {
        if (attempt !== attempts.current) return
        setRun({ state: "error", message: toErrorMessage(err) })
      }
    )
  }

  const onExited = (attempt: number) => {
    if (handledExit.current === attempt) return
    handledExit.current = attempt
    setExited(attempt)
    setRechecking(true)
    refreshAgentReadiness(instance)
      .catch((err: unknown) => {
        console.error("[AgentDiagnostics] re-detect failed:", err)
      })
      .finally(() => {
        setRechecking(false)
        onUpdated()
      })
  }

  // "Run in terminal" waits while its terminal runs: a second update beside
  // the first would race it.
  const busy =
    run.state === "starting" ||
    (run.state === "running" && run.attempt !== exited) ||
    rechecking

  return (
    <div className="grid gap-2">
      <p className="text-xs font-medium">{t("diagnostics.updateMine.title")}</p>
      <p className="text-2xs text-muted-foreground">
        {t("diagnostics.updateMine.description")}
      </p>
      <code className="rounded-md border bg-muted/40 px-2 py-1.5 font-mono text-xs break-all select-all">
        {command}
      </code>
      <div className="flex flex-wrap gap-2">
        <CopyButton
          text={command}
          label={t("copyCommand")}
          copiedLabel={t("copied")}
        />
        <Button variant="outline" size="sm" disabled={busy} onClick={start}>
          {run.state === "starting" ? (
            <Loader2 className="animate-spin" aria-hidden />
          ) : (
            <SquareTerminal aria-hidden />
          )}
          {t("diagnostics.updateMine.run")}
        </Button>
      </div>
      {run.state === "running" && (
        // Terminal output isn't announced; the status lines around it are.
        <div
          aria-live="off"
          className="relative h-64 min-w-0 overflow-hidden rounded-lg border bg-background"
        >
          <TerminalView
            key={run.attempt}
            terminalId={run.terminalId}
            workingDir=""
            attach
            spawnOnMissing={false}
            reuseCompleted
            isActive
            isVisible
            keybarVisible={touch}
            onProcessExited={() => onExited(run.attempt)}
          />
        </div>
      )}
      {rechecking && (
        <p
          role="status"
          className="flex items-center gap-2 text-xs text-muted-foreground"
        >
          <Loader2 className="size-3.5 animate-spin" aria-hidden />
          {t("diagnostics.updateMine.rechecking", { agent })}
        </p>
      )}
      {run.state === "error" && (
        <p role="alert" className="text-xs break-words text-destructive">
          {t("diagnostics.updateMine.startFailed", { message: run.message })}
        </p>
      )}
    </div>
  )
}

function InstallLog({ t, log }: { t: InstallT; log: string }) {
  return (
    <div className="grid gap-2">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="text-xs font-medium">{t("diagnostics.lastInstallLog")}</p>
        <CopyButton text={log} label={t("copyLog")} copiedLabel={t("copied")} />
      </div>
      <pre className="max-h-40 overflow-auto rounded-md border bg-muted/30 p-2 font-mono text-2xs break-all whitespace-pre-wrap">
        {log}
      </pre>
    </div>
  )
}
