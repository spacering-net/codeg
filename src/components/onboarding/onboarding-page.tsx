"use client"

import { useCallback, useEffect, useMemo, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { Loader2 } from "lucide-react"

import { useAgentSetup } from "@/components/agents/agent-guide"
import {
  agentReadiness,
  defaultReadyInstance,
  instanceKind,
  isReady,
} from "@/components/agents/readiness-row"
import type { ImportProgress } from "@/components/import-sessions/import-sessions-window"
import type { OnboardingState } from "@/lib/agent-contract"
import {
  finishOnboarding,
  getOnboardingState,
  setOnboardingStep,
} from "@/lib/api/onboarding"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { cn } from "@/lib/utils"
import { useSources } from "@/stores/sources-store"

import { AgentsStep } from "./agents-step"
import { DoneStep } from "./done-step"
import { HistoryStep } from "./history-step"
import {
  ONBOARDING_STEPS,
  isTaskVisit,
  openingStep,
  reachedRank,
  stepRank,
  type OnboardingStep,
} from "./onboarding-steps"
import { startInFolder } from "./start-in-folder"
import { STEP_COLUMN, type StepNav } from "./step-frame"
import { StepIndicator } from "./step-indicator"
import { WelcomeStep } from "./welcome-step"

export interface OnboardingPageProps {
  /** `?section=`: the step to open at, unlocked up to there. */
  initialSection?: OnboardingStep | null
  /** `?agent=`: what a readiness link points at. */
  focusInstance?: string | null
  /** Leaves for the workspace once onboarding is finished. */
  onExit: () => void
}

/**
 * First-run onboarding (DESIGN §8A), one step at a time: welcome and
 * language, agents, optional history, done. Progress is saved as the user
 * moves on, so a reopened page resumes where they left. "Set up agents" and
 * readiness links open one step of it later on, as a task of its own.
 */
export function OnboardingPage({
  initialSection = null,
  focusInstance = null,
  onExit,
}: OnboardingPageProps) {
  const t = useTranslations("Onboarding")
  const [state, setState] = useState<OnboardingState | null>(null)
  const [loadError, setLoadError] = useState<string | null>(null)
  /** Where the user went; `null` while they are where the page opened. */
  const [movedTo, setMovedTo] = useState<OnboardingStep | null>(null)
  const [importing, setImporting] = useState(false)
  const [imported, setImported] = useState(false)
  const [folder, setFolder] = useState("")
  const [exiting, setExiting] = useState(false)
  const [startError, setStartError] = useState<string | null>(null)
  const setup = useAgentSetup()

  useEffect(() => {
    let cancelled = false
    getOnboardingState()
      .then((next) => {
        if (!cancelled) setState(next)
      })
      .catch((err: unknown) => {
        if (cancelled) return
        // Still usable from the top: progress just won't be resumed.
        setLoadError(toErrorMessage(err))
        setState({ step: "welcome" })
      })
    return () => {
      cancelled = true
    }
  }, [])

  const goTo = useCallback(
    (step: OnboardingStep) => {
      if (!state) return
      setMovedTo(step)
      if (state.done || stepRank(step) <= stepRank(state.step)) return
      setState({ ...state, step })
      setOnboardingStep(step)
        .then((saved) => {
          // Never step back: a slower answer to an earlier move can land
          // after a later one.
          setState((prev) =>
            prev && stepRank(prev.step) > stepRank(saved.step)
              ? { ...saved, step: prev.step }
              : saved
          )
        })
        .catch((err: unknown) => {
          toast.error(t("saveFailed", { message: toErrorMessage(err) }))
        })
    },
    [state, t]
  )

  const { stopSetUpAll } = setup
  const exit = useCallback(async () => {
    setExiting(true)
    stopSetUpAll()
    try {
      await finishOnboarding()
    } catch (err) {
      // Leaving must always work; the page may just show again next time.
      console.error("[Onboarding] finish failed:", err)
    }
    onExit()
  }, [onExit, stopSetUpAll])

  const { kinds } = useSources()
  const snapshots = useMemo(
    () => setup.snapshots && agentReadiness(setup.snapshots, kinds),
    [setup.snapshots, kinds]
  )
  // `null` until the agents are known; when they can't be read, there is
  // nothing to wait for.
  const unread = snapshots === null && setup.loadError === null
  const readyNames = useMemo(
    () =>
      unread
        ? null
        : (snapshots ?? [])
            .filter(isReady)
            .map((s) => getAgentLabel(instanceKind(s.instance))),
    [snapshots, unread]
  )
  const defaultAgent = useMemo(
    () => (unread ? undefined : defaultReadyInstance(snapshots ?? [])),
    [snapshots, unread]
  )
  const onImport = useCallback((phase: ImportProgress["phase"]) => {
    setImporting(phase === "importing")
    if (phase === "done") setImported(true)
  }, [])

  // Done's Start: into the chosen folder with a new conversation, or with
  // none, the workspace as it opens. A folder that won't open keeps the page
  // here, saying why, rather than leaving for somewhere else.
  const defaultKind = defaultAgent?.instance ?? null
  const start = useCallback(
    async (path: string | null) => {
      setStartError(null)
      if (path) {
        setExiting(true)
        try {
          await startInFolder(path, defaultKind)
        } catch (err) {
          setStartError(
            t("done.openFailed", { path, message: toErrorMessage(err) })
          )
          setExiting(false)
          return
        }
      }
      await exit()
    },
    [defaultKind, exit, t]
  )

  if (!state) {
    return (
      <main className="flex h-full items-center justify-center">
        <Loader2
          className="size-5 animate-spin text-muted-foreground"
          aria-hidden
        />
        <p role="status" className="sr-only">
          {t("loading")}
        </p>
      </main>
    )
  }

  const step = movedTo ?? openingStep(state, initialSection)
  const rank = stepRank(step)
  const task = isTaskVisit(state, initialSection)
  const noneReady = readyNames?.length === 0

  // One ready agent is enough to start with, whatever is left to set up.
  // From the history step on, that is no shorter than going on.
  let leave: string | null = null
  if (!task && step !== "done") {
    if (noneReady) leave = t("startWithoutAgent")
    else if (step !== "history") leave = t("skipSetup")
  }

  const nav: StepNav = {
    moved: movedTo !== null,
    task,
    busy: exiting || importing,
    onBack:
      task || rank === 0 ? undefined : () => goTo(ONBOARDING_STEPS[rank - 1]),
    onNext: () => (task ? void exit() : goTo(ONBOARDING_STEPS[rank + 1])),
    leave: leave ? { label: leave, onClick: () => void exit() } : undefined,
  }

  return (
    <div className="flex h-full min-h-0 flex-col">
      <StepIndicator
        current={step}
        reached={reachedRank(state, initialSection)}
        disabled={nav.busy}
        onSelect={goTo}
      />
      {loadError ? (
        <div className={cn(STEP_COLUMN, "shrink-0 pt-4")}>
          <p role="alert" className="text-sm text-destructive">
            {t("loadFailed", { message: loadError })}
          </p>
        </div>
      ) : null}
      {step === "welcome" ? <WelcomeStep nav={nav} /> : null}
      {step === "agents" ? (
        <AgentsStep
          nav={nav}
          setup={setup}
          snapshots={snapshots}
          focusInstance={focusInstance}
        />
      ) : null}
      {step === "history" ? (
        <HistoryStep
          nav={nav}
          sources={readyNames}
          imported={imported}
          onImport={onImport}
        />
      ) : null}
      {step === "done" ? (
        <DoneStep
          nav={nav}
          defaultAgent={defaultAgent}
          folder={folder}
          onFolderChange={setFolder}
          startError={startError}
          onStart={(path) => void start(path)}
        />
      ) : null}
      {setup.dialogs}
    </div>
  )
}
