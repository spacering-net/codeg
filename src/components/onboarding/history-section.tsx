"use client"

import { useState } from "react"
import { useFormatter, useTranslations } from "next-intl"
import { FolderSearch } from "lucide-react"

import { ImportSessionsWindow } from "@/components/import-sessions/import-sessions-window"
import { Button } from "@/components/ui/button"

import { OnboardingSection } from "./onboarding-section"

/** Projects worked on this recently start checked (DESIGN §8A). */
const RECENT_DAYS = 30

interface HistorySectionProps {
  /** Not reached yet, or no agent is ready. */
  locked: boolean
  /** No agent is ready (why it's locked once reached). */
  waitingForAgent: boolean
  /** The ready agents' names, for "the history of …". */
  sources: readonly string[]
  /** Shows "Skip" (the done section isn't unlocked yet). */
  showSkip: boolean
  onContinue: () => void
}

/**
 * Optional: brings in past projects and conversations. Nothing is scanned
 * until "Find my projects"; the scan and import are the import-sessions
 * window's own, shown in place.
 */
export function HistorySection({
  locked,
  waitingForAgent,
  sources,
  showSkip,
  onContinue,
}: HistorySectionProps) {
  const t = useTranslations("Onboarding.history")
  const format = useFormatter()
  const [importing, setImporting] = useState(false)

  const description =
    sources.length > 0
      ? t("description", {
          sources: format.list(sources, { type: "conjunction" }),
        })
      : t("descriptionNoSources")

  return (
    <OnboardingSection
      step="history"
      index={3}
      title={t("heading")}
      description={description}
      locked={locked}
      lockedHint={waitingForAgent ? t("lockedNoAgent") : t("locked")}
    >
      {importing ? (
        <div className="h-[28rem] overflow-hidden rounded-lg border">
          <ImportSessionsWindow
            focusPath={null}
            preselectRecentDays={RECENT_DAYS}
            onClose={() => {
              setImporting(false)
              onContinue()
            }}
          />
        </div>
      ) : (
        <div className="flex flex-wrap items-center gap-2">
          <Button type="button" onClick={() => setImporting(true)}>
            <FolderSearch aria-hidden />
            {t("findProjects")}
          </Button>
          {showSkip && (
            <Button type="button" variant="ghost" onClick={onContinue}>
              {t("skip")}
            </Button>
          )}
        </div>
      )}
    </OnboardingSection>
  )
}
