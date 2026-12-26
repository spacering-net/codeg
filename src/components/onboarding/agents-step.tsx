"use client"

import { useEffect, useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { ChevronRight, Loader2, Plus, RefreshCw } from "lucide-react"

import {
  AgentSetupRow,
  SET_UP_ALL_AGENTS,
  type AgentSetup,
} from "@/components/agents/agent-guide"
import {
  FEATURED_AGENT_KINDS,
  groupReadiness,
  instanceKind,
  isReady,
  readinessRowId,
} from "@/components/agents/readiness-row"
import { SettingCard } from "@/components/shared/setting-card"
import { Button } from "@/components/ui/button"
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible"
import { Skeleton } from "@/components/ui/skeleton"
import { useReducedMotion } from "@/hooks/use-chat-motion"
import { openSettingsWindow } from "@/lib/api"
import type { ReadinessSnapshot } from "@/lib/agent-contract"
import { cn } from "@/lib/utils"

import { StepFrame, type StepNav } from "./step-frame"

interface AgentsStepProps {
  nav: StepNav
  setup: AgentSetup
  /** One per agent (`agentReadiness`); `null` until the first list. */
  snapshots: readonly ReadinessSnapshot[] | null
  /** What a deep link points at (`?agent=`): the row of its agent. */
  focusInstance: string | null
}

const ROWS = "divide-y divide-border/60"

/** A line of the list that isn't an agent, in the agents' columns. */
const LINE =
  "flex h-10 w-full scroll-mt-4 items-center gap-3 px-4 text-start text-xs text-muted-foreground outline-none hover:bg-muted/60 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:ring-inset [&_svg]:size-4"
const LINE_ICON = "flex w-7 shrink-0 items-center justify-center"

/**
 * The agents: the featured ones first in their fixed order, then the other
 * detected ones by state, then the rest folded under "More agents".
 */
export function AgentsStep({
  nav,
  setup,
  snapshots,
  focusInstance,
}: AgentsStepProps) {
  const t = useTranslations("Onboarding.agents")
  const tPage = useTranslations("Onboarding")
  const reducedMotion = useReducedMotion()
  const focused = focusInstance && instanceKind(focusInstance)
  const { featured, detected, more } = useMemo(
    () => groupReadiness(snapshots ?? []),
    [snapshots]
  )
  const readyCount = (snapshots ?? []).filter(isReady).length
  const looking = snapshots === null && !setup.loadError
  const toSetUp = featured.filter(
    (s) => SET_UP_ALL_AGENTS.includes(s.instance) && !isReady(s)
  )
  const focusInMore = more.some((s) => s.instance === focused)
  const [moreChoice, setMoreChoice] = useState<boolean | null>(null)
  const moreOpen = moreChoice ?? focusInMore
  const moreLine = useRef<HTMLButtonElement>(null)

  const unfold = (open: boolean) => {
    setMoreChoice(open)
    if (!open) return
    // The line is often the last one in view: what it opened would be out of
    // it, as if nothing had happened.
    requestAnimationFrame(() => {
      moreLine.current?.scrollIntoView({
        behavior: reducedMotion ? "auto" : "smooth",
        block: "start",
      })
    })
  }

  // A deep link lands on its row once the rows are there. Coming back to the
  // step doesn't: it opens at its top like the others.
  const { moved } = nav
  const landed = useRef(false)
  useEffect(() => {
    if (moved || !focused || !snapshots || landed.current) return
    landed.current = true
    requestAnimationFrame(() => {
      document
        .getElementById(readinessRowId(focused))
        ?.scrollIntoView({ block: "center" })
    })
  }, [moved, focused, snapshots])

  const row = (snapshot: ReadinessSnapshot) => (
    <li key={snapshot.instance}>
      <AgentSetupRow
        setup={setup}
        snapshot={snapshot}
        highlighted={snapshot.instance === focused}
      />
    </li>
  )
  const addAgent = (
    <button
      type="button"
      className={LINE}
      onClick={() => void openSettingsWindow("agents")}
    >
      <span className={LINE_ICON}>
        <Plus aria-hidden />
      </span>
      {t("addAgent")}
    </button>
  )

  return (
    <StepFrame
      nav={nav}
      title={
        readyCount === 0
          ? t("headingNoneReady")
          : t("headingReady", { count: readyCount })
      }
      description={
        looking
          ? t("loading")
          : readyCount === 0 && !nav.task
            ? t("descriptionNoneReady")
            : t("description")
      }
      aside={
        <>
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label={t("redetect")}
            title={t("redetect")}
            disabled={setup.refreshing || setup.settingUpAll || looking}
            onClick={() => void setup.refresh()}
          >
            <RefreshCw
              className={cn(setup.refreshing && "animate-spin")}
              aria-hidden
            />
          </Button>
          {setup.settingUpAll ? (
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={setup.stopSetUpAll}
            >
              <Loader2 className="animate-spin" aria-hidden />
              {t("stop")}
            </Button>
          ) : toSetUp.some((s) => s.fix !== undefined) ? (
            <Button
              type="button"
              // With an agent ready, going on is what stands out.
              variant={readyCount === 0 ? "default" : "outline"}
              size="sm"
              onClick={() => setup.setUpAll(toSetUp.map((s) => s.instance))}
            >
              {t("setUpAll")}
            </Button>
          ) : null}
        </>
      }
      primary={{
        label: nav.task ? tPage("finish") : tPage("continue"),
        onClick: nav.onNext,
        disabled: !nav.task && readyCount === 0,
      }}
    >
      <p className="sr-only" role="status">
        {setup.settingUpAll ? t("settingUp") : looking ? t("loading") : ""}
      </p>
      {setup.loadError ? (
        <p role="alert" className="text-sm text-destructive">
          {t("loadFailed", { message: setup.loadError })}
        </p>
      ) : null}
      {looking ? (
        <SettingCard aria-hidden>
          {FEATURED_AGENT_KINDS.map((kind) => (
            <div key={kind} className="flex h-14 items-center gap-3 px-4">
              <Skeleton className="size-7" />
              <div className="space-y-2">
                <Skeleton className="h-3 w-24" />
                <Skeleton className="h-2.5 w-44" />
              </div>
            </div>
          ))}
        </SettingCard>
      ) : null}
      {snapshots ? (
        <SettingCard>
          {featured.length + detected.length > 0 ? (
            <ul aria-label={tPage("steps.agents")} className={ROWS}>
              {[...featured, ...detected].map(row)}
            </ul>
          ) : null}
          {more.length === 0 ? (
            addAgent
          ) : (
            <Collapsible open={moreOpen} onOpenChange={unfold}>
              <CollapsibleTrigger ref={moreLine} className={LINE}>
                <span className={LINE_ICON}>
                  <ChevronRight
                    className={cn(
                      "transition-transform rtl:rotate-180",
                      moreOpen && "rotate-90 rtl:rotate-90"
                    )}
                    aria-hidden
                  />
                </span>
                {t("moreAgents", { count: more.length })}
              </CollapsibleTrigger>
              <CollapsibleContent
                className={cn(ROWS, "border-t border-border/60")}
              >
                <ul aria-label={t("moreLabel")} className={ROWS}>
                  {more.map(row)}
                </ul>
                {addAgent}
              </CollapsibleContent>
            </Collapsible>
          )}
        </SettingCard>
      ) : null}
    </StepFrame>
  )
}
