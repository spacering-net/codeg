"use client"

import { useCallback, useEffect, useMemo, useRef, useState } from "react"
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
import { Button } from "@/components/ui/button"
import type { OnboardingState } from "@/lib/agent-contract"
import {
  finishOnboarding,
  getOnboardingState,
  setOnboardingStep,
} from "@/lib/api/onboarding"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { useSources } from "@/stores/sources-store"

import { AgentsSection } from "./agents-section"
import { DoneSection } from "./done-section"
import { HistorySection } from "./history-section"
import {
  onboardingSectionId,
  reachedRank,
  scrollToSection,
  stepRank,
  type OnboardingStep,
} from "./onboarding-steps"
import { startInFolder } from "./start-in-folder"
import { WelcomeSection } from "./welcome-section"

export interface OnboardingPageProps {
  /** `?section=`: unlocked up to and scrolled to on open. */
  initialSection?: OnboardingStep | null
  /** `?agent=`: what a readiness link points at. */
  focusInstance?: string | null
  /** Leaves for the workspace once onboarding is finished. */
  onExit: () => void
}

/**
 * First-run onboarding (DESIGN §8A): one page, sections unlocking top to
 * bottom — welcome and language, agents, optional history, done. Progress is
 * saved as the user moves on, so a reopened page resumes where they left.
 */
export function OnboardingPage({
  initialSection = null,
  focusInstance = null,
  onExit,
}: OnboardingPageProps) {
  const t = useTranslations("Onboarding")
  const [state, setState] = useState<OnboardingState | null>(null)
  const [loadError, setLoadError] = useState<string | null>(null)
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

  // A `?section=` link scrolls there once the page knows what's unlocked.
  const linkedScrollDone = useRef(false)
  useEffect(() => {
    if (!state || !initialSection || linkedScrollDone.current) return
    linkedScrollDone.current = true
    scrollToSection(initialSection)
  }, [state, initialSection])

  const advance = useCallback(
    (step: OnboardingStep) => {
      if (!state) return
      if (state.done || stepRank(step) <= stepRank(state.step)) {
        scrollToSection(step)
        return
      }
      setState({ ...state, step })
      scrollToSection(step)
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
  const readyNames = useMemo(
    () =>
      (snapshots ?? [])
        .filter(isReady)
        .map((s) => getAgentLabel(instanceKind(s.instance))),
    [snapshots]
  )
  const defaultAgent = useMemo(
    () => defaultReadyInstance(snapshots ?? []),
    [snapshots]
  )

  // Done's Start: into the chosen folder with a new conversation, or with
  // none, the workspace as it opens. A folder that won't open keeps the page
  // here, saying why, rather than leaving for somewhere else.
  const defaultKind = defaultAgent?.instance ?? null
  const start = useCallback(
    async (folder: string | null) => {
      setStartError(null)
      if (folder) {
        setExiting(true)
        try {
          await startInFolder(folder, defaultKind)
        } catch (err) {
          setStartError(
            t("done.openFailed", {
              path: folder,
              message: toErrorMessage(err),
            })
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

  const reached = reachedRank(state, initialSection)
  const anyReady = readyNames.length > 0

  return (
    <div className="flex h-full min-h-0 flex-col">
      <main
        aria-labelledby={`${onboardingSectionId("welcome")}-heading`}
        className="min-h-0 flex-1 overflow-y-auto"
      >
        <div className="mx-auto flex w-full max-w-2xl flex-col gap-4 px-6 py-8">
          {loadError && (
            <p role="alert" className="text-sm text-destructive">
              {t("loadFailed", { message: loadError })}
            </p>
          )}
          <WelcomeSection
            showGetStarted={reached < stepRank("agents")}
            onGetStarted={() => advance("agents")}
          />
          <AgentsSection
            setup={setup}
            snapshots={snapshots}
            locked={reached < stepRank("agents")}
            focusInstance={focusInstance}
            showContinue={reached === stepRank("agents")}
            onContinue={() => advance("history")}
          />
          <HistorySection
            locked={reached < stepRank("history") || !anyReady}
            waitingForAgent={reached >= stepRank("history") && !anyReady}
            sources={readyNames}
            showSkip={reached === stepRank("history")}
            onContinue={() => advance("done")}
          />
          <DoneSection
            locked={reached < stepRank("done")}
            defaultAgent={defaultAgent}
            starting={exiting}
            startError={startError}
            onStart={(folder) => void start(folder)}
          />
        </div>
      </main>
      <footer className="flex shrink-0 items-center justify-between gap-3 border-t px-6 py-3">
        <p className="text-xs text-muted-foreground">{t("footerHint")}</p>
        {/* One ready agent is enough to start with, whatever is left above.
            Once the last section is open, its own Start knows the folder. */}
        {!(anyReady && reached >= stepRank("done")) && (
          <Button
            type="button"
            variant={anyReady ? "default" : "ghost"}
            size="sm"
            disabled={exiting}
            onClick={() => void exit()}
          >
            {anyReady ? t("done.start") : t("startWithoutAgent")}
          </Button>
        )}
      </footer>
      {setup.dialogs}
    </div>
  )
}
