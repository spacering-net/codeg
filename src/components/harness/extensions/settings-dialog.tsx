"use client"

/**
 * An extension's settings dialog (prototype ⑥): `<ExtensionSettingsForm>`
 * plus, for an extension granted `hooks:permission` or
 * `permissions:respond`, the "answer permissions automatically" switch
 * (`extensions_set_auto_answer_permissions`, on by default). Export name and
 * props are final.
 */

import { useId, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { Switch } from "@/components/ui/switch"
import { ExtensionSettingsForm } from "@/components/extensions/settings-form"
import { McpDialogFrame } from "@/components/harness/mcp/mcp-dialog-frame"
import { useOptionalHarnessView } from "@/contexts/harness-view-context"
import { setAutoAnswerPermissions } from "@/lib/extensions/api"
import { useExtensionText } from "@/lib/extensions/text"
import type { ExtensionListItem } from "@/lib/extensions/types.gen"
import { extMessageOf, reloadExtensions } from "./extensions-state"

export interface ExtensionSettingsDialogProps {
  item: ExtensionListItem
  onClose: () => void
}

export function ExtensionSettingsDialog({
  item,
  onClose,
}: ExtensionSettingsDialogProps) {
  const t = useTranslations("extensions.U1")
  const text = useExtensionText()
  const view = useOptionalHarnessView()
  const switchId = useId()
  const title = text(item.title) || item.instance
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
      if (view) void reloadExtensions(view.slots)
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
    <McpDialogFrame
      title={t("settings.title", { title })}
      onRequestClose={onClose}
      size="wide"
      // The form ends in its own buttons (Cancel and Save, or Close when
      // there is nothing to set): one row, not a second one under it.
    >
      <div className="space-y-4">
        {autoAnswer !== null && (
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
        )}
        <ExtensionSettingsForm
          instance={item.instance}
          onSaved={() => {
            if (view) void reloadExtensions(view.slots)
          }}
          onCancel={onClose}
          emptyText={
            autoAnswer !== null ? t("settings.noOtherSettings") : undefined
          }
        />
      </div>
    </McpDialogFrame>
  )
}
