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
  /** Without its margins, its icon and its sign-in: part of a page about
   *  that one agent, which has them. */
  bare?: boolean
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
  format: Format,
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

function advisoryText(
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
  bare = false,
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
    const label = fixLabel(t, fix)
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

  const stateText = state ?? statusText(t, format, status, snapshot)
  const advisories = (snapshot.advisories ?? []).flatMap(
    (advisory) => advisoryText(t, format, advisory) ?? []
  )
  // In a list, a ready agent says what it runs on; where its program is only
  // on hover.
  const account = connection ?? (ready ? authText(t, snapshot) : undefined)
  const line = bare
    ? [stateText]
    : ready && state === undefined
      ? [account, snapshot.version, ...advisories]
      : [stateText, connection, ...advisories]
  const inFull = bare
    ? stateText
    : ready
      ? [account, stateText, ...advisories].filter(Boolean).join(" · ")
      : undefined

  return (
    <div
      id={readinessRowId(snapshot.instance)}
      data-slot="readiness-row"
      data-status={status}
      data-highlighted={highlighted || undefined}
      className={cn(
        "flex items-start gap-3",
        !bare && "relative min-h-14 px-4 py-2",
        highlighted && "bg-primary/8",
        className
      )}
    >
      {/* The icon and the button stay beside the name and its line (`h-10`
          both), whatever a failure adds under them. */}
      {bare ? null : (
        <span aria-hidden className="flex h-10 shrink-0 items-center">
          <AgentIcon
            agentType={instanceKind(snapshot.instance)}
            className="size-7"
          />
        </span>
      )}
      <div className="min-w-0 flex-1">
        <div className="truncate text-sm leading-5 font-medium">{name}</div>
        <div className="flex flex-wrap items-center gap-x-3 text-xs leading-5">
          <p
            className={cn(
              "max-w-full min-w-0",
              ready ? "truncate" : "break-words",
              bare && !ready ? "text-foreground" : "text-muted-foreground"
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
        {bare && advisories.length > 0 ? (
          <div className="text-xs leading-5 text-muted-foreground">
            {advisories.map((advisory) => (
              <p key={advisory}>{advisory}</p>
            ))}
          </div>
        ) : null}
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
            className={cn(
              "rtl:-scale-x-100",
              bare
                ? "mt-2 h-1"
                : "absolute inset-x-0 bottom-0 h-0.5 rounded-none"
            )}
            aria-label={stateText}
          />
        ) : null}
      </div>
      {main ? (
        <div className="flex h-10 shrink-0 items-center">
          <Button
            type="button"
            variant={bare && !ready && !installing ? "default" : "outline"}
            size="sm"
            className={cn(!bare && "min-w-24 sm:min-w-30")}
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
      ) : ready && !bare ? (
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
