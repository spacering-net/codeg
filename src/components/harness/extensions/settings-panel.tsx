"use client"

/**
 * An extension's settings, as the detail's Settings tab shows them:
 * `<ExtensionSettingsForm>` plus, for an extension granted `hooks:permission`
 * or `permissions:respond`, the "answer permissions automatically" switch
 * (`extensions_set_auto_answer_permissions`, on by default), set apart as
 * Codeg's own.
 */

import { useId, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { Switch } from "@/components/ui/switch"
import { ExtensionSettingsForm } from "@/components/extensions/settings-form"
import { useOptionalHarnessView } from "@/contexts/harness-view-context"
import { setAutoAnswerPermissions } from "@/lib/extensions/api"
import type { ExtensionListItem } from "@/lib/extensions/types.gen"
import { extMessageOf, reloadExtensionsView } from "./extensions-state"

export interface ExtensionSettingsPanelProps {
  item: ExtensionListItem
}

export function ExtensionSettingsPanel({ item }: ExtensionSettingsPanelProps) {
  const t = useTranslations("extensions.U1")
  const view = useOptionalHarnessView()
  const switchId = useId()
  // `null`: the extension cannot answer permissions, so there is no switch.
  const [autoAnswer, setAutoAnswer] = useState<boolean | null>(
    item.autoAnswerPermissions ?? null
  )
  const [saving, setSaving] = useState(false)

  const toggle = async (next: boolean) => {
    const prev = autoAnswer
    setAutoAnswer(next)
    setSaving(true)
    try {
      await setAutoAnswerPermissions(item.instance, next)
      if (view) reloadExtensionsView(view.slots, item.instance)
    } catch (error) {
      setAutoAnswer(prev)
      toast.error(t("settings.autoAnswerFailed"), {
        description: extMessageOf(error),
      })
    } finally {
      setSaving(false)
    }
  }

  return (
    <div className="min-w-0 space-y-4">
      {autoAnswer !== null && (
        <section className="min-w-0 space-y-3 border-b pb-4">
          <h4 className="text-xs font-medium text-muted-foreground">
            {t("settings.fromCodeg")}
          </h4>
          <div className="flex min-w-0 items-start gap-3 rounded-lg border px-3 py-2.5">
            <div className="min-w-0 flex-1 space-y-1">
              <label htmlFor={switchId} className="text-sm font-medium">
                {t("settings.autoAnswer")}
              </label>
              <p className="text-xs text-muted-foreground">
                {t("settings.autoAnswerHint")}
              </p>
            </div>
            <Switch
              id={switchId}
              checked={autoAnswer}
              disabled={saving}
              onCheckedChange={(next) => void toggle(next)}
            />
          </div>
        </section>
      )}
      <ExtensionSettingsForm
        instance={item.instance}
        onSaved={() => {
          // Saved settings may start an extension that waited for them: the
          // row and the detail say so.
          if (view) reloadExtensionsView(view.slots, item.instance)
        }}
        emptyText={
          autoAnswer !== null ? t("settings.noOtherSettings") : undefined
        }
      />
    </div>
  )
}
