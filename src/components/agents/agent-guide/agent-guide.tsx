"use client"

import { useEffect, useId, useMemo, useState } from "react"
import { useTranslations } from "next-intl"
import { Loader2, Plus, RefreshCw } from "lucide-react"

import {
  ReadinessRow,
  groupReadiness,
  instanceLabel,
  isReady,
} from "@/components/agents/readiness-row"
import { Button } from "@/components/ui/button"
import { openSettingsWindow } from "@/lib/api"
import { shouldOfferAgentGuide } from "@/lib/api/onboarding"
import { cn } from "@/lib/utils"

import { useAgentSetup } from "./use-agent-setup"

export interface AgentGuideProps {
  className?: string
}

/**
 * The new-conversation area's guide when no agent is ready (DESIGN §8A):
 * the featured and detected agents' readiness rows, "Re-detect" and "Add an
 * agent…". It asks the backend whether to show itself, and goes away once an
 * agent is ready.
 */
export function AgentGuide({ className }: AgentGuideProps) {
  const t = useTranslations("AgentReadiness.guide")
  const headingId = useId()
  const [offered, setOffered] = useState<boolean | null>(null)

  useEffect(() => {
    let cancelled = false
    shouldOfferAgentGuide()
      .then((offer) => {
        if (!cancelled) setOffered(offer)
      })
      .catch((err: unknown) => {
        console.error("[AgentGuide] guide check failed:", err)
        if (!cancelled) setOffered(false)
      })
    return () => {
      cancelled = true
    }
  }, [])

  const setup = useAgentSetup({ enabled: offered === true })
  const snapshots = setup.snapshots
  const rows = useMemo(() => {
    const { featured, detected } = groupReadiness(snapshots ?? [])
    return [...featured, ...detected]
  }, [snapshots])

  if (offered !== true) return null

  // Once an agent is ready the guide steps aside, but an open sign-in or
  // install stays up to show its result: the dialogs sit beside the section,
  // so it going away doesn't remount them.
  const guide = snapshots?.some(isReady) ? null : (
    <section
      aria-labelledby={headingId}
      className={cn(
        "mx-auto w-full max-w-xl space-y-3 rounded-xl border bg-card p-4",
        className
      )}
    >
      <div className="space-y-1">
        <h2 id={headingId} className="text-sm font-semibold">
          {t("title")}
        </h2>
        <p className="text-xs text-muted-foreground">{t("description")}</p>
      </div>
      {snapshots === null && !setup.loadError && (
        <p
          role="status"
          className="flex items-center gap-2 text-xs text-muted-foreground"
        >
          <Loader2 className="size-3.5 animate-spin" aria-hidden />
          {t("loading")}
        </p>
      )}
      {setup.loadError && (
        <p role="alert" className="text-xs text-destructive">
          {t("loadFailed", { message: setup.loadError })}
        </p>
      )}
      {rows.length > 0 && (
        <ul aria-label={t("listLabel")} className="space-y-2">
          {rows.map((snapshot) => (
            <li key={snapshot.instance}>
              <ReadinessRow
                snapshot={snapshot}
                name={instanceLabel(snapshot.instance)}
                busy={setup.busy.has(snapshot.instance)}
                error={setup.errors[snapshot.instance]}
                onFix={(fix) => setup.fix(snapshot.instance, fix)}
                onCancelInstall={() => setup.cancelInstall(snapshot.instance)}
              />
            </li>
          ))}
        </ul>
      )}
      <div className="flex flex-wrap items-center gap-2">
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={setup.refreshing}
          onClick={() => void setup.refresh()}
        >
          <RefreshCw
            className={cn(setup.refreshing && "animate-spin")}
            aria-hidden
          />
          {t("redetect")}
        </Button>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          onClick={() => void openSettingsWindow("agents")}
        >
          <Plus aria-hidden />
          {t("addAgent")}
        </Button>
      </div>
    </section>
  )

  return (
    <>
      {guide}
      {setup.dialogs}
    </>
  )
}
