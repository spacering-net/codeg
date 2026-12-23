"use client"

/**
 * An extension's settings, as the detail's Settings tab shows them:
 * `<ExtensionSettingsForm>` plus Codeg's own switches, set apart as such:
 *
 * - "answer permissions automatically"
 *   (`extensions_set_auto_answer_permissions`, on by default), for an
 *   extension granted `hooks:permission` or `permissions:respond`;
 * - "keep pages open in the background" (`extensions_set_keep_pages_alive`,
 *   the manifest's `keepPagesAlive` until switched), for one whose panels
 *   open as a page.
 */

import { useId, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { Switch } from "@/components/ui/switch"
import { ExtensionSettingsForm } from "@/components/extensions/settings-form"
import { useOptionalHarnessView } from "@/contexts/harness-view-context"
import {
  setAutoAnswerPermissions,
  setKeepPagesAlive,
} from "@/lib/extensions/api"
import type { ExtensionListItem } from "@/lib/extensions/types.gen"
import { extMessageOf, reloadExtensionsView } from "./extensions-state"

export interface ExtensionSettingsPanelProps {
  item: ExtensionListItem
}

/** How many of Codeg's own switches {@link ExtensionSettingsPanel} shows for
 *  `item`. */
export function codegSwitchCount(item: ExtensionListItem): number {
  return (
    (item.autoAnswerPermissions != null ? 1 : 0) +
    (item.keepPagesAlive != null ? 1 : 0)
  )
}

export function ExtensionSettingsPanel({ item }: ExtensionSettingsPanelProps) {
  const t = useTranslations("extensions.U1")
  const view = useOptionalHarnessView()
  const { instance } = item
  const reload = () => {
    if (view) reloadExtensionsView(view.slots, instance)
  }
  const codegSwitches = codegSwitchCount(item) > 0

  return (
    <div className="min-w-0 space-y-4">
      {codegSwitches && (
        <section className="min-w-0 space-y-3 border-b pb-4">
          <h4 className="text-xs font-medium text-muted-foreground">
            {t("settings.fromCodeg")}
          </h4>
          {item.autoAnswerPermissions != null && (
            <CodegSwitch
              initial={item.autoAnswerPermissions}
              label={t("settings.autoAnswer")}
              hint={t("settings.autoAnswerHint")}
              failed={t("settings.autoAnswerFailed")}
              save={(next) => setAutoAnswerPermissions(instance, next)}
              onSaved={reload}
            />
          )}
          {item.keepPagesAlive != null && (
            <CodegSwitch
              initial={item.keepPagesAlive}
              label={t("settings.keepPages")}
              hint={t("settings.keepPagesHint")}
              failed={t("settings.keepPagesFailed")}
              save={(next) => setKeepPagesAlive(instance, next)}
              onSaved={reload}
            />
          )}
        </section>
      )}
      <ExtensionSettingsForm
        instance={instance}
        // Saved settings may start an extension that waited for them: the
        // row and the detail say so.
        onSaved={reload}
        emptyText={codegSwitches ? t("settings.noOtherSettings") : undefined}
      />
    </div>
  )
}

/** One of Codeg's switches: saved as it is flipped, put back when the write
 *  is refused. */
function CodegSwitch({
  initial,
  label,
  hint,
  failed,
  save,
  onSaved,
}: {
  initial: boolean
  label: string
  hint: string
  /** The title of the toast when the write is refused. */
  failed: string
  save: (next: boolean) => Promise<void>
  onSaved: () => void
}) {
  const switchId = useId()
  const [checked, setChecked] = useState(initial)
  const [saving, setSaving] = useState(false)

  const toggle = async (next: boolean) => {
    const prev = checked
    setChecked(next)
    setSaving(true)
    try {
      await save(next)
      onSaved()
    } catch (error) {
      setChecked(prev)
      toast.error(failed, { description: extMessageOf(error) })
    } finally {
      setSaving(false)
    }
  }

  return (
    <div className="flex min-w-0 items-start gap-3 rounded-lg border px-3 py-2.5">
      <div className="min-w-0 flex-1 space-y-1">
        <label htmlFor={switchId} className="text-sm font-medium">
          {label}
        </label>
        <p className="text-xs text-muted-foreground">{hint}</p>
      </div>
      <Switch
        id={switchId}
        checked={checked}
        disabled={saving}
        onCheckedChange={(next) => void toggle(next)}
      />
    </div>
  )
}
