"use client"

import { useEffect, useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { ChevronRight, Loader2, Plus, RefreshCw, Sparkles } from "lucide-react"

import {
  SET_UP_ALL_AGENTS,
  type AgentSetup,
} from "@/components/agents/agent-guide"
import {
  ReadinessRow,
  groupReadiness,
  instanceLabel,
  isReady,
  readinessRowId,
} from "@/components/agents/readiness-row"
import { Button } from "@/components/ui/button"
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible"
import { openSettingsWindow } from "@/lib/api"
import type { ReadinessSnapshot } from "@/lib/agent-contract"
import { cn } from "@/lib/utils"

import { OnboardingSection } from "./onboarding-section"

interface AgentsSectionProps {
  setup: AgentSetup
  locked: boolean
  /** The row a deep link points at (`?agent=`). */
  focusInstance: string | null
  /** Shows "Continue" (the history section isn't unlocked yet). */
  showContinue: boolean
  onContinue: () => void
}

function RowList({
  snapshots,
  setup,
  focusInstance,
  label,
}: {
  snapshots: readonly ReadinessSnapshot[]
  setup: AgentSetup
  focusInstance: string | null
  label: string
}) {
  if (snapshots.length === 0) return null
  return (
    <ul aria-label={label} className="space-y-2">
      {snapshots.map((snapshot) => (
        <li key={snapshot.instance}>
          <ReadinessRow
            snapshot={snapshot}
            name={instanceLabel(snapshot.instance)}
            busy={setup.busy.has(snapshot.instance)}
            error={setup.errors[snapshot.instance]}
            highlighted={snapshot.instance === focusInstance}
            onFix={(fix) => setup.fix(snapshot.instance, fix)}
            onCancelInstall={() => setup.cancelInstall(snapshot.instance)}
          />
        </li>
      ))}
    </ul>
  )
}

/**
 * The agents section: featured agents first in their fixed order, then the
 * other detected ones by state, then the rest folded under "More agents".
 */
export function AgentsSection({
  setup,
  locked,
  focusInstance,
  showContinue,
  onContinue,
}: AgentsSectionProps) {
  const t = useTranslations("Onboarding.agents")
  const snapshots = setup.snapshots
  const groups = useMemo(() => groupReadiness(snapshots ?? []), [snapshots])
  const readyCount = (snapshots ?? []).filter(isReady).length
  const toSetUp = groups.featured.filter((s) =>
    SET_UP_ALL_AGENTS.includes(s.instance)
  )
  const needsSetUp = toSetUp.some((s) => !isReady(s) && s.fix !== undefined)
  const focusInMore = groups.more.some((s) => s.instance === focusInstance)
  const [moreChoice, setMoreChoice] = useState<boolean | null>(null)
  const moreOpen = moreChoice ?? focusInMore

  // A deep link lands on its row once the rows are there.
  const focusedRef = useRef(false)
  useEffect(() => {
    if (locked || !focusInstance || !snapshots || focusedRef.current) return
    focusedRef.current = true
    requestAnimationFrame(() => {
      document
        .getElementById(readinessRowId(focusInstance))
        ?.scrollIntoView({ behavior: "smooth", block: "center" })
    })
  }, [locked, focusInstance, snapshots])

  const aside = setup.settingUpAll ? (
    <Button
      type="button"
      variant="outline"
      size="sm"
      onClick={setup.stopSetUpAll}
    >
      <Loader2 className="animate-spin" aria-hidden />
      {t("stop")}
    </Button>
  ) : (
    <>
      <Button
        type="button"
        variant="ghost"
        size="sm"
        disabled={setup.refreshing || snapshots === null}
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
        size="sm"
        disabled={!needsSetUp}
        onClick={() => setup.setUpAll(toSetUp.map((s) => s.instance))}
      >
        <Sparkles aria-hidden />
        {t("setUpAll")}
      </Button>
    </>
  )

  return (
    <OnboardingSection
      step="agents"
      index={2}
      title={
        readyCount === 0
          ? t("headingNoneReady")
          : t("headingReady", { count: readyCount })
      }
      description={t("description")}
      aside={aside}
      locked={locked}
      lockedHint={t("locked")}
    >
      <div className="space-y-4">
        <p className="sr-only" role="status">
          {setup.settingUpAll ? t("settingUp") : ""}
        </p>
        {snapshots === null && !setup.loadError && (
          <p
            role="status"
            className="flex items-center gap-2 text-sm text-muted-foreground"
          >
            <Loader2 className="size-4 animate-spin" aria-hidden />
            {t("loading")}
          </p>
        )}
        {setup.loadError && (
          <p role="alert" className="text-sm text-destructive">
            {t("loadFailed", { message: setup.loadError })}
          </p>
        )}
        <RowList
          snapshots={groups.featured}
          setup={setup}
          focusInstance={focusInstance}
          label={t("featuredLabel")}
        />
        <RowList
          snapshots={groups.detected}
          setup={setup}
          focusInstance={focusInstance}
          label={t("detectedLabel")}
        />
        {snapshots !== null && (
          <Collapsible open={moreOpen} onOpenChange={setMoreChoice}>
            <CollapsibleTrigger asChild>
              <Button type="button" variant="ghost" size="sm">
                <ChevronRight
                  className={cn(
                    "transition-transform rtl:rotate-180",
                    moreOpen && "rotate-90 rtl:rotate-90"
                  )}
                  aria-hidden
                />
                {t("moreAgents", { count: groups.more.length })}
              </Button>
            </CollapsibleTrigger>
            <CollapsibleContent className="mt-2 space-y-2">
              <RowList
                snapshots={groups.more}
                setup={setup}
                focusInstance={focusInstance}
                label={t("moreLabel")}
              />
              <Button
                type="button"
                variant="ghost"
                size="sm"
                onClick={() => void openSettingsWindow("agents")}
              >
                <Plus aria-hidden />
                {t("addAgent")}
              </Button>
            </CollapsibleContent>
          </Collapsible>
        )}
        {showContinue && (
          <div className="flex items-center justify-end gap-3">
            {readyCount === 0 && (
              <p className="text-xs text-muted-foreground">
                {t("continueHint")}
              </p>
            )}
            <Button
              type="button"
              disabled={readyCount === 0}
              onClick={onContinue}
            >
              {t("continue")}
            </Button>
          </div>
        )}
      </div>
    </OnboardingSection>
  )
}
