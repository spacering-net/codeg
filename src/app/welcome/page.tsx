"use client"

import { Suspense, useCallback, useEffect } from "react"
import { useRouter, useSearchParams } from "next/navigation"
import { useTranslations } from "next-intl"

import { AppTitleBar } from "@/components/layout/app-title-bar"
import { OnboardingPage } from "@/components/onboarding/onboarding-page"
import {
  parseOnboardingStep,
  resumeQuery,
} from "@/components/onboarding/onboarding-steps"
import { SignInNotices } from "@/components/agents/sign-in/sign-in-notices"
import { AppToaster } from "@/components/ui/app-toaster"
import { RemoteConnectionGate } from "@/contexts/remote-connection-context"
import { isWelcomeWindow } from "@/lib/browser/window-label"
import { homeRoute, replaceInto } from "@/lib/mobile-ui"

const TOAST_DURATION_MS = 6000

// `/welcome?section=agents` opens at a step (Settings → Agents' "Set up
// agents"); `/welcome?agent=<instance>` at an agent's row (a readiness link).
// `next` is the workspace's entry query a first run arrived with (`?srn=`,
// `?harness=`); the way out hands back that and nothing of this page's own.
// In the desktop window of its own the way out is closing it: the workspace is
// still there beside it.
function WelcomePageInner() {
  const t = useTranslations("Onboarding")
  const router = useRouter()
  const searchParams = useSearchParams()
  const focusInstance = searchParams.get("agent")
  const initialSection =
    parseOnboardingStep(searchParams.get("section")) ??
    (focusInstance ? "agents" : null)
  const next = resumeQuery(searchParams.get("next"))

  useEffect(() => {
    document.title = `${t("pageTitle")} - codeg`
  }, [t])

  const exit = useCallback(async () => {
    if (isWelcomeWindow()) {
      const { getCurrentWindow } = await import("@tauri-apps/api/window")
      await getCurrentWindow().close()
      return
    }
    replaceInto(homeRoute() + next, router.replace)
  }, [next, router])

  return (
    <div className="flex h-screen flex-col overflow-hidden bg-background text-foreground">
      <AppTitleBar
        center={
          <div className="text-sm font-semibold tracking-tight">
            {t("pageTitle")}
          </div>
        }
      />
      <div className="min-h-0 flex-1">
        <OnboardingPage
          initialSection={initialSection}
          focusInstance={focusInstance}
          onExit={exit}
        />
      </div>
      <SignInNotices />
      <AppToaster
        position="bottom-right"
        duration={TOAST_DURATION_MS}
        closeButton
      />
    </div>
  )
}

export default function WelcomePage() {
  return (
    <Suspense>
      <RemoteConnectionGate>
        <WelcomePageInner />
      </RemoteConnectionGate>
    </Suspense>
  )
}
