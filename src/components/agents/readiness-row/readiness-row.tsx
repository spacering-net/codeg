"use client"

import { useEffect, useState, type ReactNode } from "react"
import { useFormatter, useTranslations } from "next-intl"
import { Check, Copy, Loader2 } from "lucide-react"

import { AgentIcon } from "@/components/agent-icon"
import { failureReason } from "@/components/settings/agents/install/install-model"
import { Button } from "@/components/ui/button"
import { Progress } from "@/components/ui/progress"
import type {
  Advisory,
  ReadinessFix,
  ReadinessSnapshot,
} from "@/lib/agent-contract"
import { cn, copyTextToClipboard } from "@/lib/utils"

import { installProgressText } from "./install-progress"
import {
  instanceKind,
  readinessRowId,
  readinessStatus,
  type ReadinessStatus,
} from "./readiness-status"

type ReadinessT = ReturnType<typeof useTranslations<"AgentReadiness">>

const COPIED_RESET_MS = 2000

export interface ReadinessRowProps {
  snapshot: ReadinessSnapshot
  /** The instance's display name. */
  name: string
  /** A fix for this row is running. */
  busy?: boolean
  /** Why the last fix failed. */
  error?: string | null
  /** The fix the user picked. Without it the row shows no actions. */
  onFix?: (fix: ReadinessFix) => void
  /** Stops the row's install. Without it a running install offers none. */
  onCancelInstall?: () => void
  /** The state in words, where the list knows more than the snapshot. */
  state?: string
  /** What the agent runs on, said where its sign-in would be. */
  connection?: string
  /** The row's buttons, in place of the one for its fix. */
  actions?: ReactNode
  /** Draws attention to the row, e.g. when a deep link lands on it. */
  highlighted?: boolean
  className?: string
}

function fixLabel(t: ReadinessT, fix: ReadinessFix | undefined): string | null {
  switch (fix) {
    case "enable":
      return t("fix.enable")
    case "install":
      return t("fix.install")
    case "install_runtime":
      return t("fix.installRuntime")
    case "use_managed":
      return t("fix.useManaged")
    case "update_mine":
      return t("fix.updateMine")
    case "sign_in":
      return t("fix.signIn")
    case "repair_shared_folder":
      return t("fix.repairSharedFolder")
    case "choose_binary":
      return t("fix.chooseBinary")
    default:
      return null
  }
}

function sourceText(t: ReadinessT, snapshot: ReadinessSnapshot): string {
  const { source, version } = snapshot
  const parts: string[] = []
  if (source?.origin === "mine") {
    parts.push(t("source.mine"))
    if (source.path) parts.push(source.path)
  } else if (source?.origin === "codeg") {
    parts.push(t("source.codeg"))
  } else {
    parts.push(t("status.ready"))
  }
  if (version) parts.push(version)
  return parts.join(" · ")
}

function statusText(
  t: ReadinessT,
  format: ReturnType<typeof useFormatter>,
  status: ReadinessStatus,
  snapshot: ReadinessSnapshot
): string {
  switch (status) {
    case "ready":
      return sourceText(t, snapshot)
    case "checking":
      return t("status.checking")
    case "installing":
      return snapshot.install.type === "installing"
        ? installProgressText(t, format, snapshot.install)
        : t("status.installing")
    case "install_failed":
      return t("status.installFailed")
    case "needs_sign_in":
      return t("status.needsSignIn")
    case "too_old":
      if (snapshot.version && snapshot.min_version) {
        return t("status.tooOldNeeds", {
          version: snapshot.version,
          min: snapshot.min_version,
        })
      }
      return snapshot.version
        ? t("status.tooOld", { version: snapshot.version })
        : t("status.tooOldNoVersion")
    case "needs_runtime":
      return t("status.needsRuntime")
    case "not_installed":
      return t("status.notInstalled")
    case "disabled":
      return t("status.disabled")
    case "broken":
      return t("status.broken")
    case "unknown":
      return t("status.unknown")
  }
}

/**
 * Sign-in state. `unknown` is its own wording and never reads as signed out
 * (DESIGN §8): Codeg couldn't tell, and the agent still launches.
 */
function authText(t: ReadinessT, snapshot: ReadinessSnapshot): string {
  switch (snapshot.auth) {
    case "signed_in":
      return t("auth.signedIn")
    case "signed_out":
      return t("auth.signedOut")
    default:
      return t("auth.unknown")
  }
}

function AdvisoryLine({ advisory }: { advisory: Advisory }) {
  const t = useTranslations("AgentReadiness")
  const format = useFormatter()
  let text: string
  switch (advisory.type) {
    case "update_available":
      text = t("advisory.updateAvailable", { version: advisory.version })
      break
    case "held_back":
      text = t("advisory.heldBack", { version: advisory.version })
      break
    case "rolled_back":
      text = t("advisory.rolledBack", { from: advisory.from, to: advisory.to })
      break
    case "credential_expiring": {
      const at = new Date(advisory.at)
      if (Number.isNaN(at.getTime())) return null
      text = t("advisory.credentialExpiring", {
        at: format.dateTime(at, { dateStyle: "medium" }),
      })
      break
    }
    default:
      return null
  }
  return <p>{text}</p>
}

/** Under the text, at the end, where both don't fit (a phone). */
function Buttons({ children }: { children: ReactNode }) {
  return (
    <div className="ms-auto flex max-w-full shrink-0 flex-wrap items-center justify-end gap-1.5">
      {children}
    </div>
  )
}

/**
 * One agent instance's readiness: icon, name, its one state and the one
 * action that fixes it. Takes everything as props and fetches nothing, so the
 * onboarding page, the agent guide and the settings list all show the same
 * row for the same snapshot.
 */
export function ReadinessRow({
  snapshot,
  name,
  busy = false,
  error,
  onFix,
  onCancelInstall,
  state,
  connection,
  actions,
  highlighted = false,
  className,
}: ReadinessRowProps) {
  const t = useTranslations("AgentReadiness")
  const format = useFormatter()
  const [copied, setCopied] = useState<"log" | "command" | null>(null)

  useEffect(() => {
    if (copied === null) return
    const timer = setTimeout(() => setCopied(null), COPIED_RESET_MS)
    return () => clearTimeout(timer)
  }, [copied])

  const status = readinessStatus(snapshot)
  const moving = status === "installing" || status === "checking"
  const primaryLabel = moving ? null : fixLabel(t, snapshot.fix)
  const failedLog =
    snapshot.install.type === "failed" ? snapshot.install.log : null
  const installing =
    snapshot.install.type === "installing" ? snapshot.install : null
  const failure = status === "install_failed" ? failureReason(failedLog) : null
  const stateText = state ?? statusText(t, format, status, snapshot)
  const updateCommand =
    status === "too_old" ? (snapshot.update_command ?? null) : null
  const account =
    connection ?? (status === "ready" ? authText(t, snapshot) : null)
  const advisories = (snapshot.advisories ?? []).filter(
    (a) => a.type !== "unknown"
  )

  const copy = (what: "log" | "command", text: string) => {
    void copyTextToClipboard(text).then((ok) => {
      if (ok) setCopied(what)
    })
  }

  let buttons: ReactNode = null
  if (installing?.cancellable && onCancelInstall) {
    buttons = (
      <Button
        type="button"
        variant="outline"
        size="sm"
        className="ms-auto"
        onClick={onCancelInstall}
      >
        {t("cancelInstall")}
      </Button>
    )
  } else if (actions) {
    buttons = <Buttons>{actions}</Buttons>
  } else if (onFix) {
    buttons = (
      <Buttons>
        {updateCommand && (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => copy("command", updateCommand)}
          >
            {copied === "command" ? <Check /> : <Copy />}
            {copied === "command" ? t("copied") : t("copyCommand")}
          </Button>
        )}
        {failedLog !== null && (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => copy("log", failedLog)}
          >
            {copied === "log" ? <Check /> : <Copy />}
            {copied === "log" ? t("copied") : t("copyLog")}
          </Button>
        )}
        {failedLog !== null && snapshot.fix !== "choose_binary" && (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            disabled={busy}
            onClick={() => onFix("choose_binary")}
          >
            {t("fix.chooseBinary")}
          </Button>
        )}
        {primaryLabel && snapshot.fix && (
          <Button
            type="button"
            variant={status === "ready" ? "outline" : "default"}
            size="sm"
            disabled={busy}
            onClick={() => {
              if (snapshot.fix) onFix(snapshot.fix)
            }}
          >
            {busy && <Loader2 className="animate-spin" aria-hidden />}
            {status === "install_failed" ? t("retry") : primaryLabel}
          </Button>
        )}
      </Buttons>
    )
  }

  return (
    <div
      id={readinessRowId(snapshot.instance)}
      data-slot="readiness-row"
      data-status={status}
      className={cn(
        "flex flex-col gap-2 rounded-lg border bg-card px-3 py-2.5 transition-shadow",
        highlighted && "ring-2 ring-ring/50",
        className
      )}
    >
      <div className="flex flex-wrap items-start gap-x-3 gap-y-2">
        <span aria-hidden className="mt-0.5 flex shrink-0">
          <AgentIcon
            agentType={instanceKind(snapshot.instance)}
            className="size-6"
          />
        </span>
        <div className="min-w-0 flex-[1_1_8rem]">
          <div className="truncate text-sm font-medium">{name}</div>
          <p
            className={cn(
              "flex min-w-0 items-center gap-1.5 text-xs",
              status === "ready" ? "text-muted-foreground" : "text-foreground"
            )}
            aria-live="polite"
            aria-atomic="true"
          >
            {moving && (
              <Loader2
                className="size-3 shrink-0 animate-spin text-muted-foreground"
                aria-hidden
              />
            )}
            <span className="truncate">{stateText}</span>
          </p>
          {account && (
            <p className="text-xs break-words text-muted-foreground">
              {account}
            </p>
          )}
          {advisories.length > 0 && (
            <div className="mt-0.5 space-y-0.5 text-xs text-muted-foreground">
              {advisories.map((advisory, index) => (
                <AdvisoryLine key={index} advisory={advisory} />
              ))}
            </div>
          )}
        </div>
        {buttons}
      </div>
      {status === "installing" && (
        <Progress
          value={installing?.progress ?? 0}
          className="h-1"
          aria-label={stateText}
        />
      )}
      {failure && (
        <p className="line-clamp-3 text-xs break-words text-destructive">
          {failure}
        </p>
      )}
      {error && (
        <p role="alert" className="text-xs text-destructive">
          {error}
        </p>
      )}
    </div>
  )
}
