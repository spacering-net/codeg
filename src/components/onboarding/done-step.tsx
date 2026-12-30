"use client"

import { useEffect, useId, useState } from "react"
import { useTranslations } from "next-intl"
import { Loader2 } from "lucide-react"

import { AgentIcon } from "@/components/agent-icon"
import { instanceKind } from "@/components/agents/readiness-row"
import { DirectoryPathInput } from "@/components/shared/directory-path-input"
import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import { Button } from "@/components/ui/button"
import { loadFolderHistory, openSettingsWindow } from "@/lib/api"
import type { ReadinessSnapshot } from "@/lib/agent-contract"
import { getAgentLabel } from "@/lib/custom-agents"
import type { FolderHistoryEntry } from "@/lib/types"

import { StepFrame, type StepNav } from "./step-frame"

/** How many of the last opened folders are offered as one-click picks. */
const RECENT_FOLDERS = 5

interface DoneStepProps {
  nav: StepNav
  /** The first ready featured agent: new conversations start with it. `null`:
   *  none is ready; `undefined`: not known yet. */
  defaultAgent: ReadinessSnapshot | null | undefined
  /** The project folder as typed, kept while the user looks at other steps. */
  folder: string
  onFolderChange: (folder: string) => void
  /** Why the last Start didn't get its folder open. */
  startError: string | null
  /** Start, in `folder` (a trimmed path) or, with `null`, the workspace. */
  onStart: (folder: string | null) => void
}

export function DoneStep({
  nav,
  defaultAgent,
  folder,
  onFolderChange,
  startError,
  onStart,
}: DoneStepProps) {
  const t = useTranslations("Onboarding.done")
  const fieldId = useId()
  const recentId = useId()
  const [recent, setRecent] = useState<FolderHistoryEntry[]>([])

  // Read when the step opens, so projects the history step just brought in
  // are among them. Only a shortcut: without it the field still works.
  useEffect(() => {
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
  }, [])

  const chosen = folder.trim()
  const agent = defaultAgent && instanceKind(defaultAgent.instance)

  return (
    <StepFrame
      nav={nav}
      title={t("heading")}
      primary={{
        label: t("start"),
        onClick: () => onStart(chosen || null),
        busy: nav.busy,
      }}
    >
      <SettingCard>
        <div className="flex min-h-14 flex-wrap items-center gap-x-3 gap-y-2 px-4 py-2 text-sm">
          {agent ? (
            <>
              <span aria-hidden className="flex">
                <AgentIcon agentType={agent} className="size-7" />
              </span>
              <p className="min-w-0 flex-[1_1_10rem]">
                {t("defaultAgent", { agent: getAgentLabel(agent) })}
              </p>
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="ms-auto"
                onClick={() => void openSettingsWindow("agents")}
              >
                {t("changeDefault")}
              </Button>
            </>
          ) : defaultAgent === null ? (
            <p className="text-muted-foreground">{t("noAgent")}</p>
          ) : (
            <Loader2
              aria-hidden
              className="size-4 animate-spin text-muted-foreground"
            />
          )}
        </div>
        <SettingRow
          className="px-4 py-3"
          title={t("folderLabel")}
          description={t("folderHint")}
          htmlFor={fieldId}
        >
          <DirectoryPathInput
            id={fieldId}
            value={folder}
            onValueChange={onFolderChange}
            placeholder={t("folderPlaceholder")}
            browseLabel={t("browseFolder")}
            browserTitle={t("browseFolder")}
            disabled={nav.busy}
          />
          {recent.length > 0 ? (
            <div
              role="group"
              aria-labelledby={recentId}
              className="flex flex-wrap items-center gap-1.5"
            >
              <span
                id={recentId}
                className="me-1 text-xs text-muted-foreground"
              >
                {t("recentLabel")}
              </span>
              {recent.map((entry) => (
                <Button
                  key={entry.id}
                  type="button"
                  variant="outline"
                  size="xs"
                  title={entry.path}
                  aria-pressed={chosen === entry.path}
                  disabled={nav.busy}
                  className="max-w-48 aria-pressed:border-primary"
                  onClick={() => onFolderChange(entry.path)}
                >
                  <span className="truncate">{entry.name}</span>
                </Button>
              ))}
            </div>
          ) : null}
          {startError ? (
            <p role="alert" className="text-sm text-destructive">
              {startError}
            </p>
          ) : null}
        </SettingRow>
      </SettingCard>
    </StepFrame>
  )
}
