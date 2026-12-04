"use client"

import { useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import {
  Check,
  Copy,
  ServerCog,
  Settings2,
  TriangleAlert,
  Unlink,
} from "lucide-react"
import { Button } from "@/components/ui/button"
import { copyTextToClipboard } from "@/lib/utils"

/** Why the project's `origin` cannot take the pull request — what the
 *  delivery dialog shows instead of its form until a check passes. */
export type DeliverRemoteProblem =
  | { kind: "missing" }
  | { kind: "unsupported"; host: string; remoteUrl: string }
  | { kind: "failed" }

export function sameRemoteProblem(
  a: DeliverRemoteProblem | null,
  b: DeliverRemoteProblem | null
): boolean {
  if (a == null || b == null) return a === b
  if (a.kind !== b.kind) return false
  if (a.kind === "unsupported" && b.kind === "unsupported") {
    return a.host === b.host && a.remoteUrl === b.remoteUrl
  }
  return true
}

const ICONS = {
  missing: Unlink,
  unsupported: ServerCog,
  failed: TriangleAlert,
} as const

/**
 * The remote check that did not pass: what is wrong, and the way out — the
 * commands that give a project its `origin`, or the settings where a
 * self-hosted host becomes one codeg recognises. Checking again is the
 * dialog's own footer action.
 */
export function DeliverRemoteBlocked({
  problem,
  onOpenSettings,
}: {
  problem: DeliverRemoteProblem
  onOpenSettings: () => void
}) {
  const t = useTranslations("Tasks")
  const Icon = ICONS[problem.kind]
  const host = problem.kind === "unsupported" ? problem.host : ""
  const title =
    problem.kind === "missing"
      ? t("deliverPrRemoteMissingTitle")
      : problem.kind === "unsupported"
        ? t("deliverPrRemoteUnsupportedTitle", { host })
        : t("deliverPrRemoteFailedTitle")
  const body =
    problem.kind === "missing"
      ? t("deliverPrRemoteMissingBody")
      : problem.kind === "unsupported"
        ? t("deliverPrRemoteUnsupportedBody", { host })
        : t("deliverPrRemoteFailed")
  const url = `<${t("deliverPrRemoteUrlPlaceholder")}>`

  return (
    <div
      className="flex flex-col gap-3 rounded-lg border bg-muted/40 p-4"
      data-testid="deliver-pr-remote-blocked"
    >
      <div className="flex gap-3">
        <div className="flex size-8 shrink-0 items-center justify-center rounded-full bg-background ring-1 ring-border">
          <Icon className="size-4 text-muted-foreground" aria-hidden />
        </div>
        <div className="flex min-w-0 flex-col gap-1 pt-1">
          <p className="text-sm font-medium break-words">{title}</p>
          <p className="text-sm text-muted-foreground">{body}</p>
        </div>
      </div>
      {problem.kind === "missing" ? (
        <div className="flex flex-col gap-1.5 sm:pl-11">
          <CommandLine command={`git remote add origin ${url}`} />
          <p className="pt-1 text-xs text-muted-foreground">
            {t("deliverPrRemoteMissingSetUrl")}
          </p>
          <CommandLine command={`git remote set-url origin ${url}`} />
        </div>
      ) : null}
      {problem.kind === "unsupported" ? (
        <div className="flex flex-col items-start gap-2.5 sm:pl-11">
          <code className="max-w-full rounded-md border bg-background px-2 py-1 font-mono text-xs break-all">
            {problem.remoteUrl}
          </code>
          <Button
            type="button"
            variant="outline"
            size="sm"
            onClick={onOpenSettings}
          >
            <Settings2 />
            {t("deliverPrRemoteOpenSettings")}
          </Button>
        </div>
      ) : null}
    </div>
  )
}

function CommandLine({ command }: { command: string }) {
  const t = useTranslations("Tasks")
  const [copied, setCopied] = useState(false)
  const timer = useRef(0)
  useEffect(() => () => window.clearTimeout(timer.current), [])
  const copy = async () => {
    if (!(await copyTextToClipboard(command))) return
    setCopied(true)
    window.clearTimeout(timer.current)
    timer.current = window.setTimeout(() => setCopied(false), 1500)
  }
  return (
    <div className="flex items-center gap-1 rounded-md border bg-background py-0.5 pr-0.5 pl-2.5">
      <code className="min-w-0 flex-1 truncate font-mono text-xs">
        {command}
      </code>
      <Button
        type="button"
        variant="ghost"
        size="icon"
        className="size-7 shrink-0"
        aria-label={t("deliverPrRemoteCopy", { command })}
        onClick={() => void copy()}
      >
        {copied ? <Check /> : <Copy />}
      </Button>
    </div>
  )
}
