"use client"

import { useCallback, useState } from "react"
import { useFormatter, useTranslations } from "next-intl"
import { Loader2 } from "lucide-react"

import {
  ImportSessionsWindow,
  type ImportProgress,
} from "@/components/import-sessions/import-sessions-window"
import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import { Button } from "@/components/ui/button"

import { StepFrame, type FooterAction, type StepNav } from "./step-frame"

/** Projects worked on this recently start checked (DESIGN §8A). */
const RECENT_DAYS = 30

interface HistoryStepProps {
  nav: StepNav
  /** The ready agents' names, whose history it is; `null` until known. */
  sources: readonly string[] | null
  /** Something was brought in on this visit. */
  imported: boolean
  /** Told how the import stands: while it runs, nothing leads away. */
  onImport: (phase: ImportProgress["phase"]) => void
}

/**
 * Optional: brings in past projects and conversations. Nothing is scanned
 * until "Find my projects"; the scan and import are the import-sessions
 * window's own, shown in place with their buttons in the step's footer.
 */
export function HistoryStep({
  nav,
  sources,
  imported,
  onImport,
}: HistoryStepProps) {
  const t = useTranslations("Onboarding.history")
  const tPage = useTranslations("Onboarding")
  const tImport = useTranslations("ImportSessions")
  const format = useFormatter()
  // `null` until the user first goes in: coming out again is a move too.
  const [importing, setImporting] = useState<boolean | null>(null)
  const [progress, setProgress] = useState<ImportProgress | null>(null)

  const onProgress = useCallback(
    (next: ImportProgress) => {
      setProgress(next)
      onImport(next.phase)
    },
    [onImport]
  )

  const forward: FooterAction = {
    label: nav.task
      ? tPage("finish")
      : imported
        ? tPage("continue")
        : t("skip"),
    onClick: nav.onNext,
    quiet: !imported,
  }

  if (importing) {
    const running = progress?.phase === "importing"
    // Something to choose from: bringing it in is the thing to do next.
    const found =
      running || (progress?.phase === "ready" && progress.importable > 0)
        ? progress
        : null
    return (
      <StepFrame
        key="import"
        nav={{
          ...nav,
          moved: true,
          onBack: () => {
            setImporting(false)
            setProgress(null)
          },
        }}
        title={t("heading")}
        fill
        primary={
          found
            ? {
                label: tImport(running ? "importing" : "importSelected"),
                onClick: found.importSelected,
                disabled: found.selected === 0,
                busy: running,
              }
            : forward
        }
        secondary={found ? forward : undefined}
      >
        <div className="min-h-0 flex-1">
          <ImportSessionsWindow
            focusPath={null}
            preselectRecentDays={RECENT_DAYS}
            onProgress={onProgress}
          />
        </div>
      </StepFrame>
    )
  }

  return (
    <StepFrame
      key="find"
      nav={{ ...nav, moved: nav.moved || importing !== null }}
      title={t("heading")}
      description={t("description")}
      primary={forward}
    >
      {sources === null ? (
        <Loader2
          aria-hidden
          className="mx-auto my-10 size-5 animate-spin text-muted-foreground"
        />
      ) : sources.length === 0 ? (
        <p className="text-sm text-muted-foreground">{t("lockedNoAgent")}</p>
      ) : (
        <SettingCard>
          <SettingRow
            className="px-4 py-3"
            title={format.list(sources, { type: "conjunction" })}
            description={t("hint")}
            control={
              <Button
                type="button"
                variant={imported ? "outline" : "default"}
                size="sm"
                onClick={() => setImporting(true)}
              >
                {t("findProjects")}
              </Button>
            }
          />
        </SettingCard>
      )}
    </StepFrame>
  )
}
