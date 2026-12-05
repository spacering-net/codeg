"use client"

import { useEffect, useRef, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { Check, Copy, Settings2 } from "lucide-react"
import { Button } from "@/components/ui/button"
import { copyTextToClipboard } from "@/lib/utils"

/** Why the project's `origin` cannot take the pull request — what the
 *  delivery dialog shows instead of its form until a check passes. */
export type DeliverRemoteProblem =
  | { kind: "missing" }
  | { kind: "unsupported"; host: string }
  | { kind: "failed" }

export function sameRemoteProblem(
  a: DeliverRemoteProblem | null,
  b: DeliverRemoteProblem | null
): boolean {
  if (a == null || b == null) return a === b
  if (a.kind !== b.kind) return false
  if (a.kind === "unsupported" && b.kind === "unsupported") {
    return a.host === b.host
  }
  return true
}

/** The dialog's subtitle for a problem: what is wrong, in one sentence. */
export function useRemoteProblemDescription(): (
  problem: DeliverRemoteProblem
) => string {
  const t = useTranslations("Tasks")
  return (problem) =>
    problem.kind === "missing"
      ? t("deliverPrRemoteMissingDescription")
      : problem.kind === "unsupported"
        ? t("deliverPrRemoteUnsupportedDescription", { host: problem.host })
        : t("deliverPrRemoteFailedDescription")
}

/**
 * The way out of a remote check that did not pass, as numbered steps under
 * the subtitle that names the problem: what to do where, then come back and
 * check again (the dialog's footer action, also run on returning to the
 * window).
 */
export function DeliverRemoteBlocked({
  problem,
  onOpenSettings,
}: {
  problem: DeliverRemoteProblem
  onOpenSettings: () => void
}) {
  const t = useTranslations("Tasks")
  const url = `<${t("deliverPrRemoteUrlPlaceholder")}>`

  const first: ReactNode =
    problem.kind === "missing" ? (
      <Step n={1} text={t("deliverPrRemoteStepAddOrigin")}>
        <CommandLine command={`git remote add origin ${url}`} />
        <p className="text-xs leading-relaxed text-muted-foreground">
          {t("deliverPrRemoteSetUrlHint")}{" "}
          <code className="rounded bg-muted px-1 py-0.5 font-mono break-all">
            git remote set-url origin {url}
          </code>
        </p>
      </Step>
    ) : problem.kind === "unsupported" ? (
      <Step
        n={1}
        text={t("deliverPrRemoteStepAddAccount", { host: problem.host })}
      >
        <div>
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
      </Step>
    ) : (
      <Step n={1} text={t("deliverPrRemoteStepCheckGit")} />
    )

  return (
    <ol className="flex flex-col gap-4" data-testid="deliver-pr-remote-blocked">
      {first}
      <Step n={2} text={t("deliverPrRemoteStepRecheck")} />
    </ol>
  )
}

function Step({
  n,
  text,
  children,
}: {
  n: number
  text: string
  children?: ReactNode
}) {
  return (
    <li className="flex gap-3">
      <span
        className="flex size-5 shrink-0 items-center justify-center rounded-full bg-muted text-[11px] font-medium text-muted-foreground tabular-nums"
        aria-hidden
      >
        {n}
      </span>
      <div className="flex min-w-0 flex-1 flex-col gap-2">
        <p className="text-sm leading-5">{text}</p>
        {children}
      </div>
    </li>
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
    <div className="flex h-9 items-center gap-1 rounded-md border bg-muted/40 pr-1 pl-3">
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
