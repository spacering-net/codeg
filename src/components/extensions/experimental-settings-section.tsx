"use client"

/**
 * Settings › General › Experimental: the "Extensions" switch (plan deltas
 * D49). Off by default. The value is stored by the backend this window
 * talks to; every window follows it (`@/lib/extensions/experimental`).
 *
 * The switch stays inert until the stored value has been read, so a click
 * can never write the default over what is stored.
 */

import { useState } from "react"
import { FlaskConical } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import { SettingsSection } from "@/components/shared/settings-section"
import { Switch } from "@/components/ui/switch"
import { toErrorMessage } from "@/lib/app-error"
import {
  saveExtensionsEnabled,
  useExtensionsSwitch,
} from "@/lib/extensions/experimental"

export function ExperimentalSettingsSection() {
  const t = useTranslations("extensions.F0")
  const { enabled, known } = useExtensionsSwitch()
  // The value being written, shown at once; cleared when the write settles.
  const [pending, setPending] = useState<boolean | null>(null)
  const checked = pending ?? enabled

  const save = async (next: boolean) => {
    setPending(next)
    try {
      await saveExtensionsEnabled(next)
    } catch (error) {
      console.error("[Extensions] save experimental switch failed:", error)
      toast.error(t("experimental.saveFailed"), {
        description: toErrorMessage(error),
      })
    } finally {
      setPending(null)
    }
  }

  return (
    <SettingsSection
      icon={FlaskConical}
      title={t("experimental.title")}
      description={t("experimental.description")}
    >
      <SettingCard>
        <SettingRow
          title={t("experimental.extensions.title")}
          description={t("experimental.extensions.description")}
          htmlFor="experimental-extensions"
          control={
            <Switch
              id="experimental-extensions"
              checked={checked}
              disabled={!known || pending !== null}
              onCheckedChange={(next) => {
                void save(next)
              }}
            />
          }
        />
      </SettingCard>
    </SettingsSection>
  )
}
