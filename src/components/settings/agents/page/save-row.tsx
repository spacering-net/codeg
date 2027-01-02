"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import { Loader2, Undo2 } from "lucide-react"

import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import { toErrorMessage } from "@/lib/app-error"

export interface SaveState {
  saving: boolean
  error: string | null
  /** Runs a save, holding its error until the next one or `clear`. */
  run: (
    work: () => Promise<void>,
    describeError?: (error: unknown) => string
  ) => Promise<boolean>
  clear: () => void
}

export function useSaveState(): SaveState {
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)
  return {
    saving,
    error,
    clear: () => setError(null),
    run: async (work, describeError = toErrorMessage) => {
      setSaving(true)
      setError(null)
      try {
        await work()
        return true
      } catch (err) {
        console.error("[Settings] save failed:", err)
        setError(describeError(err))
        return false
      } finally {
        setSaving(false)
      }
    },
  }
}

/** What is stored changed under what is typed: saving would replace it. */
export function OutdatedNotice({ onLoad }: { onLoad: () => void }) {
  const t = useTranslations("AcpAgentSettings")
  return (
    <p className="text-xs leading-5 text-amber-600 dark:text-amber-400">
      {t("saves.changedMeanwhile")}{" "}
      <button
        type="button"
        className="underline underline-offset-2"
        onClick={onLoad}
      >
        {t("saves.loadNew")}
      </button>
    </p>
  )
}

/** Under a text or a form that differs from what is stored: why it can't be
 *  stored, and the two ways out of it. */
export function SaveRow({
  state,
  dirty,
  outdated = false,
  problem = null,
  onSave,
  onDiscard,
}: {
  state: SaveState
  dirty: boolean
  /** What is stored changed since the edit began. */
  outdated?: boolean
  /** Why it can't be stored as it is. */
  problem?: string | null
  onSave: () => void
  onDiscard: () => void
}) {
  const t = useTranslations("AcpAgentSettings")
  const { saving, error } = state
  const wrong = problem ?? error
  const discard = () => {
    state.clear()
    onDiscard()
  }
  return (
    <>
      {outdated && !saving ? <OutdatedNotice onLoad={discard} /> : null}
      {wrong ? <SettingsError>{wrong}</SettingsError> : null}
      {dirty || saving ? (
        <div className="flex items-center justify-end gap-2">
          <Button
            type="button"
            variant="ghost"
            size="sm"
            disabled={saving}
            onClick={discard}
          >
            <Undo2 className="size-3.5" aria-hidden="true" />
            {t("saveBar.discard")}
          </Button>
          <Button
            type="button"
            size="sm"
            disabled={saving || problem !== null}
            onClick={onSave}
          >
            {saving ? (
              <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
            ) : null}
            {saving ? t("actions.saving") : t("saves.save")}
          </Button>
        </div>
      ) : null}
    </>
  )
}
