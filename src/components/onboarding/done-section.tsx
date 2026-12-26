"use client"

import { useEffect, useId, useState } from "react"
import { useTranslations } from "next-intl"
import { ArrowRight, FolderOpen, Loader2 } from "lucide-react"

import { AgentIcon } from "@/components/agent-icon"
import { instanceKind } from "@/components/agents/readiness-row"
import { DirectoryPathInput } from "@/components/shared/directory-path-input"
import { Button } from "@/components/ui/button"
import { Label } from "@/components/ui/label"
import { loadFolderHistory, openSettingsWindow } from "@/lib/api"
import type { ReadinessSnapshot } from "@/lib/agent-contract"
import { getAgentLabel } from "@/lib/custom-agents"
import type { FolderHistoryEntry } from "@/lib/types"

import { OnboardingSection } from "./onboarding-section"

/** How many of the last opened folders are offered as one-click picks. */
const RECENT_FOLDERS = 5

interface DoneSectionProps {
  locked: boolean
  /** The first ready featured agent: new conversations start with it. */
  defaultAgent: ReadinessSnapshot | null
  starting: boolean
  /** Why the last Start didn't get its folder open. */
  startError?: string | null
  /** Start, in `folder` (a trimmed path) or, with `null`, the workspace. */
  onStart: (folder: string | null) => void
}

export function DoneSection({
  locked,
  defaultAgent,
  starting,
  startError = null,
  onStart,
}: DoneSectionProps) {
  const t = useTranslations("Onboarding.done")
  const fieldId = useId()
  const [folder, setFolder] = useState("")
  const [recent, setRecent] = useState<FolderHistoryEntry[]>([])

  // Read when the section opens, so projects the history step just brought
  // in are among them. Only a shortcut: without it the field still works.
  useEffect(() => {
    if (locked) return
    let cancelled = false
    loadFolderHistory()
      .then((entries) => {
        if (!cancelled) setRecent(entries.slice(0, RECENT_FOLDERS))
      })
      .catch((err: unknown) => {
        console.warn("[Onboarding] recent folders unavailable:", err)
      })
    return () => {
      cancelled = true
    }
  }, [locked])

  const chosen = folder.trim()

  return (
    <OnboardingSection
      step="done"
      index={4}
      title={t("heading")}
      locked={locked}
      lockedHint={t("locked")}
    >
      <div className="space-y-4">
        {defaultAgent ? (
          <div className="flex flex-wrap items-center gap-2 text-sm">
            <span aria-hidden className="flex">
              <AgentIcon
                agentType={instanceKind(defaultAgent.instance)}
                className="size-5"
              />
            </span>
            <span>
              {t("defaultAgent", {
                agent: getAgentLabel(instanceKind(defaultAgent.instance)),
              })}
            </span>
            <Button
              type="button"
              variant="link"
              size="sm"
              className="h-auto px-0"
              onClick={() => void openSettingsWindow("agents")}
            >
              {t("changeDefault")}
            </Button>
          </div>
        ) : (
          <p className="text-sm text-muted-foreground">{t("noAgent")}</p>
        )}
        <div className="space-y-2">
          <Label htmlFor={fieldId}>{t("folderLabel")}</Label>
          <DirectoryPathInput
            id={fieldId}
            value={folder}
            onValueChange={setFolder}
            placeholder={t("folderPlaceholder")}
            browseLabel={t("browseFolder")}
            browserTitle={t("browseFolder")}
            disabled={starting}
          />
          {recent.length > 0 && (
            <div
              role="group"
              aria-label={t("recentLabel")}
              className="flex flex-wrap gap-1.5"
            >
              {recent.map((entry) => (
                <Button
                  key={entry.id}
                  type="button"
                  variant="outline"
                  size="xs"
                  title={entry.path}
                  aria-pressed={chosen === entry.path}
                  disabled={starting}
                  onClick={() => setFolder(entry.path)}
                >
                  <FolderOpen data-icon="inline-start" aria-hidden />
                  {entry.name}
                </Button>
              ))}
            </div>
          )}
          <p className="text-xs text-muted-foreground">{t("folderHint")}</p>
          {startError && (
            <p role="alert" className="text-sm text-destructive">
              {startError}
            </p>
          )}
        </div>
        <Button
          type="button"
          size="lg"
          disabled={starting}
          onClick={() => onStart(chosen || null)}
        >
          {starting && <Loader2 className="animate-spin" aria-hidden />}
          {t("start")}
          {!starting && (
            <ArrowRight
              data-icon="inline-end"
              className="rtl:rotate-180"
              aria-hidden
            />
          )}
        </Button>
      </div>
    </OnboardingSection>
  )
}
