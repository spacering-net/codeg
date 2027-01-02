"use client"

/**
 * Whether conversations that were cut off go on by themselves when Codeg starts
 * again. Of the computer Codeg runs on, so a browser, a phone and a window on
 * another computer all show and change that one's. Off, each of them offers to
 * continue instead (`cut-off-turn.tsx`).
 */

import { useCallback, useEffect, useState } from "react"
import { useTranslations } from "next-intl"
import { History } from "lucide-react"
import { toast } from "sonner"

import { SettingsSection } from "@/components/shared/settings-section"
import { Switch } from "@/components/ui/switch"
import { getContinueAfterRestart, setContinueAfterRestart } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"

export function AfterRestartSettingsSection() {
  const t = useTranslations("AfterRestartSettings")
  const [enabled, setEnabled] = useState<boolean | null>(null)
  const [saving, setSaving] = useState(false)

  useEffect(() => {
    let cancelled = false
    getContinueAfterRestart()
      .then((on) => {
        if (!cancelled) setEnabled(on)
      })
      .catch((err) => {
        console.error("[Settings] load after restart failed:", err)
      })
    return () => {
      cancelled = true
    }
  }, [])

  const save = useCallback(
    async (next: boolean) => {
      setEnabled(next)
      setSaving(true)
      try {
        await setContinueAfterRestart(next)
      } catch (err) {
        setEnabled(!next)
        toast.error(t("saveFailed", { message: toErrorMessage(err) }))
      } finally {
        setSaving(false)
      }
    },
    [t]
  )

  // Not a guess at what is stored: that would read as the user's own choice.
  if (enabled === null) return null

  return (
    <SettingsSection
      icon={History}
      title={t("title")}
      description={t("description")}
      htmlFor="continue-after-restart"
      control={
        <Switch
          id="continue-after-restart"
          checked={enabled}
          disabled={saving}
          onCheckedChange={(next) => void save(next)}
        />
      }
    />
  )
}
