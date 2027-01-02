"use client"

import { useEffect, useState } from "react"
import { useFormatter, useTranslations } from "next-intl"
import { Check, Loader2 } from "lucide-react"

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
  missingRuntime,
  readinessRowId,
  readinessStatus,
  type ReadinessStatus,
} from "./readiness-status"

type ReadinessT = ReturnType<typeof useTranslations<"AgentReadiness">>
type Format = ReturnType<typeof useFormatter>

const COPIED_RESET_MS = 2000

/** Something to press in a row. */
export interface RowAction {
  label: string
  onClick: () => void
  disabled?: boolean
  /** Under way: a spinner, and it can't be pressed again. */
  busy?: boolean
}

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
  /** The row's button, in place of the one for its fix. */
  action?: RowAction
  /** The other ways to go on, as links after the state. */
  otherActions?: readonly RowAction[]
  /** Draws attention to the row, e.g. when a deep link lands on it. */
  highlighted?: boolean
  className?: string
}

/** What the button for `fix` says; `null`: there is none for it. */
export function readinessFixLabel(
  t: ReadinessT,
  fix: ReadinessFix | undefined,
  snapshot: ReadinessSnapshot | null
): string | null {
  switch (fix) {
    case "enable":
      return t("fix.enable")
    case "install":
      return t("fix.install")
    case "install_runtime":
      return t("fix.installRuntime", { runtime: missingRuntime(snapshot) })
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
    case "use_automatic":
      return t("fix.useAutomatic")
    default:
      return null
  }
}

/** That it is a copy of the user's own, and where that is; `null` for any
 *  other: that Codeg put it there is nothing they have to know. */
export function readinessSourceText(
  t: ReadinessT,
  { source }: ReadinessSnapshot
): string | null {
  return source?.origin === "mine"
    ? [t("source.mine"), source.path].filter(Boolean).join(" · ")
    : null
}

/** That it is too old, and what it takes. */
export function tooOldText(
  t: ReadinessT,
  { version, min_version: min, min_app_version: app }: ReadinessSnapshot
): string {
  if (app) return t("status.tooOldApp", { app })
  if (version && min) return t("status.tooOldNeeds", { version, min })
  return version ? t("status.tooOld", { version }) : t("status.tooOldNoVersion")
}

/** How it stands, in words. */
export function readinessStatusText(
  t: ReadinessT,
  format: Format,
  snapshot: ReadinessSnapshot,
  status: ReadinessStatus = readinessStatus(snapshot)
): string {
  switch (status) {
    case "ready":
      return [
        readinessSourceText(t, snapshot) ?? t("status.ready"),
        snapshot.version,
      ]
        .filter(Boolean)
        .join(" · ")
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
      return tooOldText(t, snapshot)
    case "needs_runtime":
      return t("status.needsRuntime", { runtime: missingRuntime(snapshot) })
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

/** What else there is to know about it, in words; `null`: nothing to say. */
export function readinessAdvisoryText(
  t: ReadinessT,
  format: Format,
  advisory: Advisory
): string | null {
  switch (advisory.type) {
    case "update_available":
      return t("advisory.updateAvailable", { version: advisory.version })
    case "held_back":
      return t("advisory.heldBack", { version: advisory.version })
    case "rolled_back":
      return t("advisory.rolledBack", {
        from: advisory.from,
        to: advisory.to,
      })
    case "unused_install":
      return t("advisory.unusedInstall", {
        version: advisory.version,
        path: advisory.path,
      })
    case "credential_expiring": {
      const at = new Date(advisory.at)
      if (Number.isNaN(at.getTime())) return null
      return t("advisory.credentialExpiring", {
        at: format.dateTime(at, { dateStyle: "medium" }),
      })
    }
    default:
      return null
  }
}

/**
 * One agent instance's readiness, a row of a divided list: icon, name, one
 * line on how it stands and, at the end, the one thing to do about it, or a
 * check mark. Takes everything as props and fetches nothing, so the
 * onboarding page, the agent guide and the settings all show the same row for
 * the same snapshot.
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
  action,
  otherActions = [],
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

  const { fix } = snapshot
  const status = readinessStatus(snapshot)
  const ready = status === "ready"
  const installing =
    snapshot.install.type === "installing" ? snapshot.install : null
  const failedLog =
    snapshot.install.type === "failed" ? snapshot.install.log : null
  const failure = status === "install_failed" ? failureReason(failedLog) : null
  const updateCommand =
    status === "too_old" ? (snapshot.update_command ?? null) : null

  const copy = (what: "log" | "command", text: string) => {
    void copyTextToClipboard(text).then((ok) => {
      if (ok) setCopied(what)
    })
  }

  let main: RowAction | null = null
  if (installing) {
    if (installing.cancellable && onCancelInstall) {
      main = { label: t("cancelInstall"), onClick: onCancelInstall }
    }
  } else if (action) {
    main = action
  } else if (onFix && status !== "checking") {
    const label = readinessFixLabel(t, fix, snapshot)
    if (fix && label) {
      main = {
        label: status === "install_failed" ? t("retry") : label,
        onClick: () => onFix(fix),
        busy,
      }
    }
  }

  const others = [...otherActions]
  if (onFix && !action) {
    if (updateCommand) {
      others.push({
        label: copied === "command" ? t("copied") : t("copyCommand"),
        onClick: () => copy("command", updateCommand),
      })
    }
    if (failedLog !== null) {
      others.push({
        label: copied === "log" ? t("copied") : t("copyLog"),
        onClick: () => copy("log", failedLog),
      })
      if (fix !== "choose_binary") {
        others.push({
          label: t("fix.chooseBinary"),
          onClick: () => onFix("choose_binary"),
          disabled: busy,
        })
      }
    }
  }

  const stateText = state ?? readinessStatusText(t, format, snapshot, status)
  const advisories = (snapshot.advisories ?? []).flatMap(
    (advisory) => readinessAdvisoryText(t, format, advisory) ?? []
  )
  // In a list, a ready agent says what it runs on; where its program is only
  // on hover.
  const account = connection ?? (ready ? authText(t, snapshot) : undefined)
  const line =
    ready && state === undefined
      ? [account, snapshot.version, ...advisories]
      : [stateText, connection, ...advisories]
  const inFull = ready
    ? [account, stateText, ...advisories].filter(Boolean).join(" · ")
    : undefined

  return (
    <div
      id={readinessRowId(snapshot.instance)}
      data-slot="readiness-row"
      data-status={status}
      data-highlighted={highlighted || undefined}
      className={cn(
        "relative flex min-h-14 items-start gap-3 px-4 py-2",
        highlighted && "bg-primary/8",
        className
      )}
    >
      {/* The icon and the button stay beside the name and its line (`h-10`
          both), whatever a failure adds under them. */}
      <span aria-hidden className="flex h-10 shrink-0 items-center">
        <AgentIcon
          agentType={instanceKind(snapshot.instance)}
          className="size-7"
        />
      </span>
      <div className="min-w-0 flex-1">
        <div className="truncate text-sm leading-5 font-medium">{name}</div>
        <div className="flex flex-wrap items-center gap-x-3 text-xs leading-5">
          <p
            className={cn(
              "max-w-full min-w-0 text-muted-foreground",
              ready ? "truncate" : "break-words"
            )}
            title={inFull}
            aria-live="polite"
            aria-atomic="true"
          >
            {line.filter(Boolean).join(" · ")}
          </p>
          {others.map((other, index) => (
            <Button
              key={index}
              type="button"
              variant="link"
              size="xs"
              // Taller to the finger than to the eye.
              className="relative h-5 rounded-sm px-0 after:absolute after:-inset-x-1.5 after:-inset-y-1"
              disabled={other.busy || other.disabled}
              onClick={other.onClick}
            >
              {other.busy ? (
                <Loader2 className="animate-spin" aria-hidden />
              ) : null}
              {other.label}
            </Button>
          ))}
        </div>
        {failure ? (
          <p className="line-clamp-3 text-xs leading-5 break-words text-destructive">
            {failure}
          </p>
        ) : null}
        {error ? (
          <p
            role="alert"
            className="text-xs leading-5 break-words text-destructive"
          >
            {error}
          </p>
        ) : null}
        {installing ? (
          <Progress
            value={installing.progress ?? 0}
            // On the row's bottom edge, where it takes no height of its own.
            className="absolute inset-x-0 bottom-0 h-0.5 rounded-none rtl:-scale-x-100"
            aria-label={stateText}
          />
        ) : null}
      </div>
      {main ? (
        <div className="flex h-10 shrink-0 items-center">
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="min-w-24 sm:min-w-30"
            disabled={main.busy || main.disabled}
            onClick={main.onClick}
          >
            {main.busy ? (
              <Loader2 className="animate-spin" aria-hidden />
            ) : null}
            {main.label}
          </Button>
        </div>
      ) : installing || status === "checking" ? (
        <span aria-hidden className="flex h-10 shrink-0 items-center">
          <Loader2 className="size-4 animate-spin text-muted-foreground" />
        </span>
      ) : ready ? (
        <span
          role="img"
          aria-label={t("status.ready")}
          className="flex h-10 shrink-0 items-center text-primary"
        >
          <Check aria-hidden className="size-4" />
        </span>
      ) : null}
    </div>
  )
}
